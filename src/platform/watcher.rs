#[cfg(windows)]
pub use crate::win32::watcher::{watch_dir, DirWatcher};

#[cfg(target_os = "macos")]
pub use crate::platform::macos::watcher::{watch_dir, DirWatcher};

#[cfg(target_os = "linux")]
pub use crate::platform::linux::watcher::{watch_dir, DirWatcher};
