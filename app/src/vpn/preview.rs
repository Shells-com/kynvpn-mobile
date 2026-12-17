//! A pretend tunnel, so the UI can be worked on (and tested) without a
//! device: it "connects" to whatever the settings say after a moment, and
//! counts some traffic.

use super::{Observer, VpnControl};
use kynvpn_core::store::Mode;
use kynvpn_core::{Store, VpnError, VpnState, VpnStatus};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Inner {
    status: VpnStatus,
    observer: Option<Arc<Observer>>,
    /// Counts connects, so one that was superseded doesn't finish.
    attempt: u64,
    connected_at: Option<Instant>,
}

pub struct Preview {
    store: Store,
    inner: Arc<Mutex<Inner>>,
    /// How long "connecting" lasts.
    delay: Duration,
}

impl Preview {
    pub fn new(store: Store) -> Self {
        Self::with_delay(store, Duration::from_millis(800))
    }

    pub fn with_delay(store: Store, delay: Duration) -> Self {
        Self {
            store,
            inner: Arc::new(Mutex::new(Inner {
                status: VpnStatus::disconnected(),
                observer: None,
                attempt: 0,
                connected_at: None,
            })),
            delay,
        }
    }

    /// What the settings would connect to, as the service would name it.
    fn target(&self) -> Result<(String, Option<String>), VpnError> {
        let settings = self.store.settings();
        match settings.mode {
            Mode::Imported => match self.store.imported() {
                Ok(Some(_)) => Ok((
                    settings.imported_name.unwrap_or_else(|| "WireGuard".into()),
                    None,
                )),
                _ => Err(VpnError::NoConfig),
            },
            Mode::Account => {
                if !matches!(self.store.token(), Ok(Some(_))) {
                    return Err(VpnError::SignedOut);
                }
                let list = self.store.server_list().map(|(l, _)| l).unwrap_or_default();
                let region = settings
                    .location
                    .as_deref()
                    .and_then(|id| list.region(id))
                    .or_else(|| list.available().find(|r| r.auto_region))
                    .or_else(|| list.available().next())
                    .ok_or(VpnError::NoServers)?;
                Ok((region.name.clone(), Some(region.country.clone())))
            }
        }
    }
}

fn set(inner: &Arc<Mutex<Inner>>, status: VpnStatus) {
    let observer = {
        let mut i = inner.lock().expect("preview lock");
        i.connected_at = (status.state == VpnState::Connected).then(Instant::now);
        i.status = status.clone();
        i.observer.clone()
    };
    if let Some(o) = observer {
        o(status);
    }
}

impl VpnControl for Preview {
    fn connect(&self) {
        let attempt = {
            let mut i = self.inner.lock().expect("preview lock");
            i.attempt += 1;
            i.attempt
        };
        let (location, country) = match self.target() {
            Ok(t) => t,
            Err(e) => return set(&self.inner, VpnStatus::failed(e)),
        };
        let connecting = VpnStatus {
            state: VpnState::Connecting,
            location: Some(location),
            country,
            ..VpnStatus::default()
        };
        set(&self.inner, connecting.clone());
        let (inner, delay) = (self.inner.clone(), self.delay);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if inner.lock().expect("preview lock").attempt != attempt {
                return;
            }
            let since = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            set(
                &inner,
                VpnStatus {
                    state: VpnState::Connected,
                    since: Some(since),
                    ..connecting
                },
            );
        });
    }

    fn disconnect(&self) {
        self.inner.lock().expect("preview lock").attempt += 1;
        set(&self.inner, VpnStatus::disconnected());
    }

    fn status(&self) -> VpnStatus {
        let i = self.inner.lock().expect("preview lock");
        let mut s = i.status.clone();
        if let Some(at) = i.connected_at {
            // Something to watch move.
            let secs = at.elapsed().as_secs();
            s.rx_bytes = secs * 48_000;
            s.tx_bytes = secs * 9_000;
        }
        s
    }

    fn observe(&self, observer: Observer) {
        self.inner.lock().expect("preview lock").observer = Some(Arc::new(observer));
    }
}
