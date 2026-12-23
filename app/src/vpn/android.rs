//! The UI's side of the Android VPN service.

use super::{InstalledApp, Observer, VpnControl};
use crate::android as jni;
use kynvpn_core::{VpnError, VpnState, VpnStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use stipple::platform::android as java;
use stipple::platform::permission::{self, Permission, PermissionStatus};

pub struct AndroidVpn;

impl AndroidVpn {
    pub fn new() -> Self {
        Self
    }
}

fn failed(error: VpnError) {
    jni::set_status(VpnStatus::failed(error));
}

fn start() {
    // The service's notification is how the user sees (and stops) the VPN
    // from outside the app, and Android 13 shows none unless asked. Once a
    // run, after the VPN's own question so the two don't come at once.
    // Android stops asking by itself once it was refused twice.
    if !ASKED_NOTIFICATIONS.swap(true, Ordering::Relaxed)
        && permission::status(Permission::Notifications) == PermissionStatus::NotDetermined
    {
        permission::request(Permission::Notifications, |answer| {
            if answer.is_granted() {
                jni::notifications_allowed();
            }
        });
    }
    if !jni::start_service() {
        failed(VpnError::Interface(
            "the VPN service couldn't be started".into(),
        ));
    }
}

/// Ask for the user's consent to the VPN if it isn't given, then start
/// the service.
fn consent_then_start() {
    match jni::consent() {
        Some(jni::Consent::Given) => start(),
        Some(jni::Consent::Ask(intent)) => {
            // Shown as connecting while the system's dialog is up.
            if !jni::status().is_active() {
                jni::set_status(VpnStatus {
                    state: VpnState::Connecting,
                    ..VpnStatus::default()
                });
            }
            // Send-able: a global reference.
            let intent = intent as usize;
            unsafe {
                java::start_activity_for_result(intent as java::jobject, move |code, _| {
                    jni::release(intent as *mut std::ffi::c_void);
                    if code == java::RESULT_OK {
                        start();
                    } else {
                        failed(VpnError::PermissionDenied);
                    }
                });
            }
        }
        None => failed(VpnError::Interface(
            "Android's VPN service can't be reached".into(),
        )),
    }
}

/// Whether the notification permission was asked for in this run.
static ASKED_NOTIFICATIONS: AtomicBool = AtomicBool::new(false);

impl VpnControl for AndroidVpn {
    fn connect(&self) {
        consent_then_start();
    }

    fn disconnect(&self) {
        jni::stop_service();
        // If the service wasn't running there is nothing to hear back from:
        // the status is ours to reset (the consent dialog was up, or it had
        // failed).
        if jni::status().state != VpnState::Disconnected && !jni::status().is_active() {
            jni::set_status(VpnStatus::disconnected());
        }
    }

    fn status(&self) -> VpnStatus {
        jni::status()
    }

    fn observe(&self, observer: Observer) {
        jni::observe(observer);
    }

    fn open_system_settings(&self) -> bool {
        jni::open_vpn_settings()
    }

    fn installed_apps(&self) -> Option<Vec<InstalledApp>> {
        let json = jni::installed_apps_json()?;
        let list: serde_json::Value = serde_json::from_str(&json).ok()?;
        Some(
            list.as_array()?
                .iter()
                .filter_map(|a| {
                    Some(InstalledApp {
                        package: a["package"].as_str()?.to_string(),
                        label: a["label"].as_str()?.to_string(),
                    })
                })
                .collect(),
        )
    }
}
