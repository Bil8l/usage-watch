#[cfg(windows)]
pub use crate::win32::process::{
    acquire_single_instance_lock, attach_parent_console, find_processes_matching,
    get_listening_tcp_port_pids, get_parent_pid, is_pid_alive, notify_existing_instance,
    open_external_url, run_hidden_cmd, set_launch_at_login, spawn_hidden_command, spawn_in_job,
    CmdOutput, JobProcessGuard, SingleInstanceGuard,
};

#[cfg(not(windows))]
pub use crate::platform::unix::process::{
    acquire_single_instance_lock, attach_parent_console, find_processes_matching,
    get_listening_tcp_port_pids, get_parent_pid, is_pid_alive, notify_existing_instance,
    open_external_url, register_activate_callback, run_hidden_cmd, set_launch_at_login,
    spawn_hidden_command, spawn_in_job, CmdOutput, JobProcessGuard, SingleInstanceGuard,
};

pub const MACOS_PRIVACY_SECURITY_URL: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension";
pub const MACOS_PRIVACY_SECURITY_FALLBACK_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?General";

pub fn is_allowed_macos_privacy_security_url(url: &str) -> bool {
    url.trim() == MACOS_PRIVACY_SECURITY_URL
}

pub fn is_allowed_unix_external_url(url: &str, is_macos: bool) -> bool {
    let trimmed = url.trim();
    if is_macos && is_allowed_macos_privacy_security_url(trimmed) {
        return true;
    }
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_privacy_security_url_allowlist_is_exact() {
        assert!(is_allowed_macos_privacy_security_url(
            MACOS_PRIVACY_SECURITY_URL
        ));
        assert!(is_allowed_macos_privacy_security_url(&format!(
            "  {}  ",
            MACOS_PRIVACY_SECURITY_URL
        )));

        for blocked in [
            "",
            MACOS_PRIVACY_SECURITY_FALLBACK_URL,
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?extra",
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension/foo",
            "x-apple.systempreferences:com.apple.SystemPreferences",
            "X-APPLE.SYSTEMPREFERENCES:com.apple.settings.PrivacySecurity.extension",
            "file:///Applications/UsageWatch.app",
            "javascript:alert(1)",
            "https://github.com/Bil8l/usage-watch",
        ] {
            assert!(
                !is_allowed_macos_privacy_security_url(blocked),
                "unexpectedly allowed macOS systempreferences URL: {}",
                blocked
            );
        }
    }

    #[test]
    fn unix_external_url_allowlist_scopes_systempreferences_to_macos() {
        assert!(is_allowed_unix_external_url(
            MACOS_PRIVACY_SECURITY_URL,
            true
        ));
        assert!(!is_allowed_unix_external_url(
            MACOS_PRIVACY_SECURITY_URL,
            false
        ));

        assert!(is_allowed_unix_external_url(
            "https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch-macOS.dmg",
            true
        ));
        assert!(is_allowed_unix_external_url(
            "http://127.0.0.1:8080/health",
            false
        ));

        for blocked in [
            "",
            "   ",
            MACOS_PRIVACY_SECURITY_FALLBACK_URL,
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?extra",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ssh://example.com",
            "https://example.com/with space",
            "https://example.com/with\nnewline",
        ] {
            assert!(
                !is_allowed_unix_external_url(blocked, true),
                "unexpectedly allowed on macOS: {}",
                blocked
            );
            assert!(
                !is_allowed_unix_external_url(blocked, false),
                "unexpectedly allowed on Linux: {}",
                blocked
            );
        }

        let overlong = format!("https://example.com/{}", "a".repeat(2050));
        assert!(!is_allowed_unix_external_url(&overlong, true));
        assert!(!is_allowed_unix_external_url(&overlong, false));
    }

    #[cfg(windows)]
    #[test]
    fn windows_open_external_url_rejects_macos_systempreferences() {
        assert!(!open_external_url(MACOS_PRIVACY_SECURITY_URL));
        assert!(!open_external_url(MACOS_PRIVACY_SECURITY_FALLBACK_URL));
        assert!(!open_external_url("file:///C:/Windows/System32/cmd.exe"));
    }
}
