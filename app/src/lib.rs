//! The Kyn VPN app: the UI, and the bridge to each platform's VPN service.
//!
//! The UI never runs the tunnel itself. On Android the tunnel lives in our
//! `VpnService` (which outlives the activity), on iOS in the Packet Tunnel
//! extension (a separate process). The UI talks to it through
//! [`vpn::VpnControl`], and both sides read what to connect to from the
//! same [`Store`](kynvpn_core::Store).

#[cfg(target_os = "android")]
mod android;
pub mod i18n;
pub mod model;
pub mod platform;
pub mod ui;
pub mod vpn;

use model::{Services, State};
use std::sync::Arc;
use stipple::prelude::*;

/// How often the clock and the traffic counters on screen move.
const TICK: Duration = Duration::from_secs(1);

/// The app over `svc`, in the platform's own look.
pub fn app(svc: Arc<Services>) -> App<State> {
    app_with_theme(svc, Theme::native())
}

/// The app over `svc`, ready to run (or to drive from a test, which wants
/// a theme Stipple draws itself: the native one leaves the OS's controls
/// to the OS, and there is none without a window).
pub fn app_with_theme(svc: Arc<Services>, theme: Theme) -> App<State> {
    let app = App::new(State::new(svc.clone()), ui::view)
        .title(i18n::t("app.name"))
        .app_info(
            stipple::platform::AppInfo::new(platform::APP_ID)
                .name("Kyn VPN")
                .version(env!("CARGO_PKG_VERSION")),
        )
        .languages(i18n::LANGUAGES)
        .theme(theme)
        .logical_size(Size::new(390.0, 760.0))
        .on_network(|_, _| {
            // The view reads the network's status; being built again is all
            // it needs.
        })
        .on_locale_change(|_, _| i18n::refresh());
    let handle = app.handle();

    // The service's status, from whichever thread it changes on.
    let on_status = handle.clone();
    svc.vpn.observe(Box::new(move |status| {
        on_status.update(move |s| s.on_status(status));
    }));

    // The clock ticks only while the app is in front.
    let ticker = Arc::new(std::sync::Mutex::new(Some(
        handle.every(TICK, |s: &mut State| s.tick()),
    )));
    let lifecycle = handle.clone();
    let app = app.on_lifecycle(move |s, event| {
        let mut ticker = ticker.lock().expect("ticker");
        match event {
            Lifecycle::Background => {
                if let Some(id) = ticker.take() {
                    lifecycle.cancel(id);
                }
            }
            Lifecycle::Foreground => {
                if ticker.is_none() {
                    *ticker = Some(lifecycle.every(TICK, |s: &mut State| s.tick()));
                }
                // Catch up with what happened meanwhile.
                s.status = s.svc.vpn.status();
                s.tick();
                s.refresh(&lifecycle);
            }
            _ => {}
        }
    });

    // What may have changed since the last run.
    let first = handle.clone();
    handle.update(move |s| s.refresh(&first));
    app
}

pub fn main() {
    let store = platform::store();
    let svc = Arc::new(Services {
        vpn: vpn::platform_control(&store),
        api: platform::api(),
        probe: kynvpn_core::connect::tcp_probe,
        store,
    });
    app(svc).run();
}

#[cfg(target_os = "android")]
mod android_entry {
    use std::ffi::c_void;
    use stipple::platform::backend::android::{self, ANativeActivity};

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn ANativeActivity_onCreate(
        activity: *mut ANativeActivity,
        saved_state: *mut c_void,
        saved_state_size: usize,
    ) {
        unsafe { android::start(activity, saved_state, saved_state_size, super::main) };
    }
}
