//! Local Account Switch Watcher
//!
//! Watches local CLI / IDE auth & daemon directories using Windows
//! `ReadDirectoryChangesW` (via `crate::win32::watcher::watch_dir`) so
//! switching accounts in Codex CLI, Antigravity IDE, Claude Code, or T3 Code
//! triggers an immediate debounced quota refresh (<1s) instead of waiting for
//! the next background poll.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::platform::paths::user_config_root;
use crate::platform::watcher::{watch_dir, DirWatcher};
use crate::utils::home_dir;

const DEBOUNCE_MS: u64 = 750;

#[derive(Clone, Copy)]
enum FileFilter {
    Exact(&'static str),
    PrefixSuffix(&'static str, &'static str),
    AuthLike,
}

impl FileFilter {
    fn matches(self, name: &str) -> bool {
        match self {
            FileFilter::Exact(target) => name.eq_ignore_ascii_case(target),
            FileFilter::PrefixSuffix(prefix, suffix) => {
                let lower = name.to_ascii_lowercase();
                lower.starts_with(prefix) && lower.ends_with(suffix)
            }
            FileFilter::AuthLike => {
                let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
                let lower = base.to_ascii_lowercase();
                if lower.ends_with(".log")
                    || lower.ends_with(".tmp")
                    || lower.ends_with(".sqlite")
                    || lower.ends_with(".db")
                    || lower.ends_with("-wal")
                    || lower.ends_with("-shm")
                {
                    return false;
                }
                lower.contains("auth")
                    || lower.contains("token")
                    || lower.contains("credential")
                    || lower == "settings.json"
            }
        }
    }
}

struct DebounceState {
    pending_reasons: Vec<&'static str>,
    deadline: Option<Instant>,
    stopped: bool,
}

struct Debouncer {
    state: Mutex<DebounceState>,
    cvar: Condvar,
}

impl Debouncer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(DebounceState {
                pending_reasons: Vec::new(),
                deadline: None,
                stopped: false,
            }),
            cvar: Condvar::new(),
        })
    }

    fn trigger(&self, reason: &'static str) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.stopped {
                return;
            }
            if !guard.pending_reasons.contains(&reason) {
                guard.pending_reasons.push(reason);
            }
            guard.deadline = Some(Instant::now() + Duration::from_millis(DEBOUNCE_MS));
            self.cvar.notify_one();
        }
    }

    fn stop(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stopped = true;
            guard.pending_reasons.clear();
            guard.deadline = None;
            self.cvar.notify_all();
        }
    }
}

fn spawn_debounce_thread(
    debouncer: Arc<Debouncer>,
    on_change: Arc<dyn Fn(&str) + Send + Sync>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("uw-watch-debounce".to_string())
        .spawn(move || {
            let mut guard = match debouncer.state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            loop {
                if guard.stopped {
                    return;
                }
                match guard.deadline {
                    None => {
                        guard = match debouncer.cvar.wait(guard) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    Some(deadline) => {
                        let now = Instant::now();
                        if now >= deadline {
                            let reasons: Vec<&'static str> =
                                std::mem::take(&mut guard.pending_reasons);
                            guard.deadline = None;
                            drop(guard);
                            if !reasons.is_empty() {
                                let joined = reasons.join(",");
                                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                    || {
                                        on_change(&joined);
                                    },
                                ));
                            }
                            guard = match debouncer.state.lock() {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        } else {
                            let wait_dur = deadline - now;
                            guard = match debouncer.cvar.wait_timeout(guard, wait_dur) {
                                Ok((g, _)) => g,
                                Err(_) => return,
                            };
                        }
                    }
                }
            }
        })
        .ok()
}

pub struct AccountWatcher {
    home_dir: PathBuf,
    custom_home: bool,
    debouncer: Option<Arc<Debouncer>>,
    debounce_thread: Option<JoinHandle<()>>,
    watchers: Vec<DirWatcher>,
}

impl AccountWatcher {
    pub fn new(home_dir_opt: Option<PathBuf>) -> Self {
        let custom_home = home_dir_opt.is_some();
        Self {
            home_dir: home_dir_opt.unwrap_or_else(home_dir),
            custom_home,
            debouncer: None,
            debounce_thread: None,
            watchers: Vec::new(),
        }
    }

    pub fn start(&mut self, on_change: Arc<dyn Fn(&str) + Send + Sync>) {
        self.dispose();

        let debouncer = Debouncer::new();
        self.debounce_thread = spawn_debounce_thread(Arc::clone(&debouncer), on_change);

        let app_data = user_config_root(self.custom_home.then_some(self.home_dir.as_path()));

        let specs: Vec<(PathBuf, bool, FileFilter, &'static str)> = vec![
            // Codex CLI auth.json switch
            (
                self.home_dir.join(".codex"),
                false,
                FileFilter::Exact("auth.json"),
                "codex:auth",
            ),
            // Orca Codex multi-account profiles (%APPDATA%/orca/codex-accounts/*/home/auth.json)
            (
                app_data.join("orca").join("codex-accounts"),
                true,
                FileFilter::AuthLike,
                "codex:auth",
            ),
            // Claude Code credentials switch
            (
                self.home_dir.join(".claude"),
                false,
                FileFilter::Exact(".credentials.json"),
                "claude:auth",
            ),
            // Antigravity IDE daemon hub & user credential scope switch
            (
                self.home_dir
                    .join(".gemini")
                    .join("antigravity")
                    .join("daemon"),
                false,
                FileFilter::PrefixSuffix("hub_", ".json"),
                "antigravity:hub",
            ),
            (
                app_data.join("Antigravity"),
                false,
                FileFilter::Exact("credential-user-scope"),
                "antigravity:scope",
            ),
            // Antigravity CLI OAuth token switch
            (
                self.home_dir.join(".gemini").join("antigravity-cli"),
                false,
                FileFilter::Exact("antigravity-oauth-token"),
                "antigravity:cli",
            ),
            // T3 Code settings / provider auth/token switch (ignore logs, caches, sqlite)
            (
                self.home_dir.join(".t3").join("userdata"),
                false,
                FileFilter::Exact("settings.json"),
                "t3:settings",
            ),
            (
                self.home_dir
                    .join(".t3")
                    .join("userdata")
                    .join("providers")
                    .join("antigravity"),
                false,
                FileFilter::AuthLike,
                "t3:antigravity",
            ),
            (
                self.home_dir
                    .join(".t3")
                    .join("userdata")
                    .join("providers")
                    .join("codex"),
                false,
                FileFilter::AuthLike,
                "t3:codex",
            ),
        ];

        for (dir, recursive, filter, reason) in specs {
            if !dir.is_dir() {
                continue;
            }
            let db = Arc::clone(&debouncer);
            if let Some(watcher) = watch_dir(dir, recursive, move |name| {
                if !name.is_empty() && filter.matches(name) {
                    db.trigger(reason);
                }
            }) {
                self.watchers.push(watcher);
            }
        }

        self.debouncer = Some(debouncer);
    }

    pub fn dispose(&mut self) {
        if let Some(ref debouncer) = self.debouncer {
            debouncer.stop();
        }
        self.watchers.clear();
        if let Some(jh) = self.debounce_thread.take() {
            let _ = jh.join();
        }
        self.debouncer = None;
    }
}

impl Drop for AccountWatcher {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn filter_rules_match_expected_files() {
        assert!(FileFilter::Exact("auth.json").matches("auth.json"));
        assert!(!FileFilter::Exact("auth.json").matches("other.json"));
        assert!(FileFilter::PrefixSuffix("hub_", ".json").matches("hub_1234.json"));
        assert!(!FileFilter::PrefixSuffix("hub_", ".json").matches("other.json"));
        assert!(FileFilter::Exact("credential-user-scope").matches("credential-user-scope"));
        assert!(!FileFilter::Exact("credential-user-scope").matches("window_state.json"));
        assert!(FileFilter::AuthLike.matches("antigravity-oauth-token"));
        assert!(FileFilter::AuthLike.matches("auth.json"));
        assert!(FileFilter::AuthLike.matches("uuid-1234\\home\\auth.json"));
        assert!(!FileFilter::AuthLike.matches("uuid-1234\\home\\debug.log"));
        assert!(!FileFilter::AuthLike.matches("debug.log"));
        assert!(!FileFilter::AuthLike.matches("statev2.sqlite-wal"));
    }

    #[test]
    fn watches_orca_codex_accounts_change_as_codex_auth() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "uw_watcher_orca_test_{}_{}",
            std::process::id(),
            seq
        ));
        let orca_home = user_config_root(Some(&root))
            .join("orca")
            .join("codex-accounts")
            .join("profile-1")
            .join("home");
        fs::create_dir_all(&orca_home).unwrap();

        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);

        let mut watcher = AccountWatcher::new(Some(root.clone()));
        watcher.start(Arc::new(move |reason| {
            if let Ok(mut list) = events_cb.lock() {
                list.push(reason.to_string());
            }
        }));

        thread::sleep(Duration::from_millis(80));
        fs::write(orca_home.join("auth.json"), "{\"tokens\":{\"access_token\":\"abc\"}}").unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !events.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }

        watcher.dispose();
        let captured = events.lock().unwrap().clone();
        assert_eq!(captured, vec!["codex:auth".to_string()]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watches_codex_auth_change_and_disposes_cleanly() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "uw_watcher_test_{}_{}",
            std::process::id(),
            seq
        ));
        let codex_dir = root.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();

        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);

        let mut watcher = AccountWatcher::new(Some(root.clone()));
        watcher.start(Arc::new(move |reason| {
            if let Ok(mut list) = events_cb.lock() {
                list.push(reason.to_string());
            }
        }));

        // Give watcher thread a brief moment to arm ReadDirectoryChangesW
        thread::sleep(Duration::from_millis(80));

        // Ignored file should not trigger
        fs::write(codex_dir.join("ignored.txt"), "x").unwrap();
        // Matching file triggers debounced callback
        fs::write(codex_dir.join("auth.json"), "{\"token\":\"1\"}").unwrap();
        thread::sleep(Duration::from_millis(50));
        fs::write(codex_dir.join("auth.json"), "{\"token\":\"2\"}").unwrap();

        // Wait for debounce window (450ms) + margin
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !events.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }

        watcher.dispose();
        let captured = events.lock().unwrap().clone();
        assert_eq!(captured, vec!["codex:auth".to_string()]);

        let _ = fs::remove_dir_all(&root);
    }
}
