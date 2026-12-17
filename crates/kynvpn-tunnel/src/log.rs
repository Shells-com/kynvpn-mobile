//! A line of diagnostics now and then: what the tunnel is doing, for
//! logcat or the system log. Never keys, tokens or packet contents.

use std::fmt;
use std::sync::OnceLock;

static LOGGER: OnceLock<fn(&str)> = OnceLock::new();

/// Send the tunnel's diagnostics to `f` (once; later calls are ignored).
/// Without one they go nowhere.
pub fn set_logger(f: fn(&str)) {
    let _ = LOGGER.set(f);
}

pub(crate) fn write(args: fmt::Arguments<'_>) {
    if let Some(f) = LOGGER.get() {
        f(&args.to_string());
    }
}

macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(format_args!($($arg)*)) };
}
pub(crate) use log;
