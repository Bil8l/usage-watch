//! Cross-platform OS directory helpers for provider configs, caches, and desktop app data.

use std::path::{Path, PathBuf};

use crate::utils::home_dir;

/// Returns the OS-standard roaming/user application config directory:
/// - Windows: `%APPDATA%` (`<home>\AppData\Roaming`)
/// - macOS: `~/Library/Application Support`
/// - Linux: `$XDG_CONFIG_HOME` (`~/.config`)
pub fn user_config_root(custom_home: Option<&Path>) -> PathBuf {
    if let Some(h) = custom_home {
        if cfg!(windows) {
            return h.join("AppData").join("Roaming");
        } else if cfg!(target_os = "macos") {
            return h.join("Library").join("Application Support");
        } else {
            return h.join(".config");
        }
    }
    let h = home_dir();
    if cfg!(windows) {
        std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join("AppData").join("Roaming"))
    } else if cfg!(target_os = "macos") {
        h.join("Library").join("Application Support")
    } else {
        std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join(".config"))
    }
}

/// Returns the OS-standard local application data / cache directory:
/// - Windows: `%LOCALAPPDATA%` (`<home>\AppData\Local`)
/// - macOS: `~/Library/Caches`
/// - Linux: `$XDG_DATA_HOME` (`~/.local/share`)
pub fn user_local_data_root(custom_home: Option<&Path>) -> PathBuf {
    if let Some(h) = custom_home {
        if cfg!(windows) {
            return h.join("AppData").join("Local");
        } else if cfg!(target_os = "macos") {
            return h.join("Library").join("Caches");
        } else {
            return h.join(".local").join("share");
        }
    }
    let h = home_dir();
    if cfg!(windows) {
        std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join("AppData").join("Local"))
    } else if cfg!(target_os = "macos") {
        h.join("Library").join("Caches")
    } else {
        std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join(".local").join("share"))
    }
}
