//! Main-thread entry points for the Sparkle updater.
use crate::core::updater::AppUpdater;
use std::sync::{Arc, OnceLock};

static UPDATER: OnceLock<Arc<AppUpdater>> = OnceLock::new();

extern "C" {
    fn uw_sparkle_start(automatic: bool);
    fn uw_sparkle_check();
    fn uw_sparkle_set_automatic(enabled: bool);
}

pub fn start(updater: Arc<AppUpdater>, automatic: bool) {
    if UPDATER.set(updater).is_ok() {
        unsafe { uw_sparkle_start(automatic) };
    }
}

pub fn check() {
    unsafe { uw_sparkle_check() };
}

pub fn set_automatic(enabled: bool) {
    unsafe { uw_sparkle_set_automatic(enabled) };
}

#[no_mangle]
pub extern "C" fn uw_sparkle_status(code: i32) {
    let Some(updater) = UPDATER.get() else { return };
    let (state, message) = match code {
        0 => ("idle", ""),
        1 => ("checking", ""),
        2 => ("up-to-date", ""),
        3 => ("error", "Updater unavailable"),
        5 => ("error", "Verification failed"),
        _ => ("error", "Update failed"),
    };
    updater.sparkle_state(state, message);
}
