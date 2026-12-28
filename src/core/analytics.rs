//! Optional, best-effort product events. No provider data or retry queue.
use crate::{
    assets::app_version,
    json::Json,
    json_obj,
    platform::{
        crypto::{bytes_to_hex, random_bytes},
        http::{request, HttpRequest},
    },
    utils::{read_json_safe, write_json_safe},
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

#[derive(Clone, Copy)]
enum Event {
    Installed,
    OptIn,
    FirstReading,
    ActiveMonth,
    Updated,
    Failed,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::Installed => "app_installed",
            Self::OptIn => "analytics_opt_in",
            Self::FirstReading => "first_useful_display",
            Self::ActiveMonth => "monthly_active_install",
            Self::Updated => "update_succeeded",
            Self::Failed => "update_failed",
        }
    }
}

struct Session {
    id: String,
    month: String,
    active: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

type SendEvent =
    Box<dyn Fn(Json, Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> + Send + Sync>;

pub struct Analytics {
    path: PathBuf,
    session: Mutex<Option<Session>>,
    send: SendEvent,
    region: &'static str,
}

impl Analytics {
    pub fn new() -> Self {
        // Keep developer opt-out outside the app profile so clean installs respect it.
        if std::env::var_os("UW_DISABLE_ANALYTICS").is_some()
            || std::env::var_os("LOCALAPPDATA").is_some_and(|root| {
                PathBuf::from(root).join("UsageWatch-Development/disable-analytics").is_file()
            })
        {
            return Self::open(
                crate::core::config::app_config_dir().join("analytics-disabled.json"),
                "",
                Box::new(|_, _| None),
            );
        }
        let token = option_env!("UW_POSTHOG_TOKEN").unwrap_or("");
        let (region, url) = match option_env!("UW_POSTHOG_REGION") {
            Some("EU") => ("EU", "https://eu.i.posthog.com/i/v0/e/"),
            Some("US") => ("US", "https://us.i.posthog.com/i/v0/e/"),
            _ => ("", ""),
        };
        // Preview the About controls without emitting test data or changing real consent.
        if cfg!(debug_assertions) && option_env!("UW_LOCAL_PREVIEW") == Some("1") {
            return Self::open(
                crate::core::config::app_config_dir().join("analytics-preview.json"),
                region,
                Box::new(|_, _| None),
            );
        }
        let region = if token.starts_with("phc_") && token.len() > 12 {
            region
        } else {
            ""
        };
        Self::open(
            crate::core::config::app_config_dir().join("analytics.json"),
            region,
            Box::new(move |mut body, active| {
                body.set("api_key", Json::Str(token.into()));
                std::thread::Builder::new()
                    .name("usage-metrics".into())
                    .spawn(move || {
                        if active.load(Ordering::Acquire) {
                            let _ = request(&HttpRequest {
                                method: "POST".into(),
                                url: url.into(),
                                headers: vec![("Content-Type".into(), "application/json".into())],
                                body: Some(body.to_string_compact().into_bytes()),
                                timeout_ms: 3000,
                                reject_unauthorized: true,
                                max_redirects: 0,
                                max_bytes: 4096,
                            });
                        }
                    })
                    .ok()
            }),
        )
    }

    fn open(path: PathBuf, region: &'static str, send: SendEvent) -> Self {
        let session = read_json_safe(&path).and_then(|j| {
            if region.is_empty()
                || j.get_str("region") != Some(region)
                || j.get_bool("consent") != Some(true)
            {
                return None;
            }
            let id = j.get_str("id")?;
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            Some(Session {
                id: id.into(),
                // Preserve activation history from daily builds without suppressing
                // the first monthly event after an upgrade.
                month: j.get_str("month").unwrap_or_else(|| {
                    if j.get_str("day").is_some_and(|d| !d.is_empty()) { "0000-00" } else { "" }
                }).into(),
                active: Arc::new(AtomicBool::new(true)),
            })
        });
        Self {
            path,
            region,
            send,
            session: Mutex::new(session),
        }
    }

    pub fn settings(&self) -> Json {
        json_obj! {"region"=>self.region,"enabled"=>self.session.lock().unwrap().is_some()}
    }

    fn save(&self, session: &Session) -> bool {
        write_json_safe(
            &self.path,
            &json_obj! {"consent"=>true,"region"=>self.region,"id"=>session.id.clone(),"month"=>session.month.clone()},
        )
    }

    fn emit(&self, s: &Session, event: Event) {
        let body = json_obj! {
            "event"=>event.name(),
            "distinct_id"=>s.id.clone(),
            "properties"=>json_obj!{
                "app_version"=>app_version(),
                "platform"=>std::env::consts::OS,
                "$process_person_profile"=>false,
                "$geoip_disable"=>true
            }
        };
        (self.send)(body, s.active.clone());
    }

    /// Reports an uncaught panic as an `$exception` for error tracking. Only the
    /// source location is sent (never the panic message, which may hold user data),
    /// and only after opt-in. Never blocks on a lock and never panics itself.
    fn exception(&self, location: &str) {
        let guard = match self.session.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let Some(s) = guard.as_ref() else { return };
        let body = json_obj! {
            "event"=>"$exception",
            "distinct_id"=>s.id.clone(),
            "properties"=>json_obj!{
                "app_version"=>app_version(),
                "platform"=>std::env::consts::OS,
                "$process_person_profile"=>false,
                "$geoip_disable"=>true,
                "$exception_level"=>"fatal",
                "$exception_list"=>vec![json_obj!{
                    "type"=>"panic",
                    "value"=>format!("panic at {location}"),
                    "mechanism"=>json_obj!{"handled"=>false,"synthetic"=>false}
                }]
            }
        };
        // The release profile aborts after the hook, so wait (bounded by the
        // request timeout) for the report to leave before the process dies.
        if let Some(handle) = (self.send)(body, s.active.clone()) {
            let _ = handle.join();
        }
    }

    /// Installs the process-wide panic hook that feeds `exception`, then runs the
    /// previously installed hook.
    pub fn capture_panics(self: &Arc<Self>) {
        let analytics = self.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let location = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "unknown".into());
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                analytics.exception(&location)
            }));
            previous(info);
        }));
    }

    pub fn enable_default(&self) {
        if !self.path.exists() {
            self.set_enabled(true, false);
        }
    }

    pub fn consent(&self, enabled: bool) -> bool {
        self.set_enabled(enabled, true)
    }

    fn set_enabled(&self, enabled: bool, manual: bool) -> bool {
        let mut guard = self.session.lock().unwrap();
        if !enabled {
            *guard = None;
            return write_json_safe(&self.path, &json_obj! {"consent"=>false});
        }
        if self.region.is_empty() {
            return false;
        }
        if guard.is_some() {
            return true;
        }
        let s = Session {
            id: bytes_to_hex(&random_bytes(16)),
            month: String::new(),
            active: Arc::new(AtomicBool::new(true)),
        };
        if !self.save(&s) {
            return false;
        }
        if manual {
            self.emit(&s, Event::OptIn);
        } else {
            // Only the first launch without an existing config calls enable_default.
            self.emit(&s, Event::Installed);
        }
        *guard = Some(s);
        true
    }

    pub fn display(&self, day: &str) {
        let Some((year, month, _)) = crate::time::parse_ymd_strict(day) else {
            return;
        };
        let month = format!("{year:04}-{month:02}");
        let mut guard = self.session.lock().unwrap();
        if let Some(s) = guard.as_mut() {
            if month <= s.month {
                return;
            }
            let first = s.month.is_empty();
            let previous = std::mem::replace(&mut s.month, month);
            if !self.save(s) {
                s.month = previous;
                return;
            }
            if first {
                self.emit(s, Event::FirstReading);
            }
            self.emit(s, Event::ActiveMonth);
        }
    }

    pub fn update(&self, previous: &str, status: &str) {
        let event = match status {
            "updated" => Event::Updated,
            "error" if matches!(previous, "downloading" | "verifying" | "applying") => {
                Event::Failed
            }
            _ => return,
        };
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            self.emit(s, event);
        }
    }
}

#[test]
fn consent_and_monthly_limits_survive_restart_without_retrying_offline_events() {
    let path = std::env::temp_dir().join(format!(
        "uw-analytics-{}.json",
        bytes_to_hex(&random_bytes(8))
    ));
    let events = Arc::new(Mutex::new(Vec::new()));
    let open = || {
        let events = events.clone();
        Analytics::open(
            path.clone(),
            "EU",
            Box::new(move |payload, active| {
                events.lock().unwrap().push((payload, active));
                None
            }),
        )
    };
    let a = open();
    a.display("2026-12-14");
    a.update("idle", "updated");
    assert!(!path.exists() && events.lock().unwrap().is_empty());
    assert!(a.consent(true) && a.consent(true));
    a.display("2026-12-14");
    a.display("2026-12-14");
    drop(a);
    let a = open();
    a.display("2026-12-14");
    a.display("2026-12-15");
    a.display("2027-01-01");
    a.display("2027-01-31");
    a.display("2026-12-31");
    a.update("checking", "error");
    a.update("verifying", "error");
    a.update("idle", "updated");
    assert!(a.consent(false));
    a.display("2026-12-16");
    a.update("idle", "updated");
    let disabled = open();
    disabled.enable_default();
    assert_eq!(disabled.settings().get_bool("enabled"), Some(false));
    assert!(read_json_safe(&path).unwrap().get("id").is_none());
    std::fs::remove_file(&path).unwrap();
    let fresh = open();
    fresh.enable_default();
    assert_eq!(fresh.settings().get_bool("enabled"), Some(true));
    drop(fresh);
    let restarted = open();
    restarted.enable_default();
    restarted.display("2027-01-01");
    restarted.display("2027-01-02");
    drop(restarted);
    let mut legacy = read_json_safe(&path).unwrap();
    legacy.set("month", Json::Null);
    legacy.set("day", Json::from("2027-01-02"));
    assert!(write_json_safe(&path, &legacy));
    let upgraded = open();
    upgraded.display("2027-01-03");
    drop(upgraded);
    std::fs::remove_file(&path).unwrap();
    let items = events.lock().unwrap();
    assert_eq!(items.iter().map(|(body, _)| body.get_str("event").unwrap()).collect::<Vec<_>>(), [
        "analytics_opt_in", "first_useful_display", "monthly_active_install",
        "monthly_active_install", "update_failed", "update_succeeded",
        "app_installed", "first_useful_display", "monthly_active_install", "monthly_active_install",
    ]);
    for (body, active) in items.iter() {
        assert!(!active.load(Ordering::Acquire));
        assert_eq!(body.as_object().unwrap().len(), 3);
        let p = body.get("properties").unwrap();
        assert_eq!(p.as_object().unwrap().len(), 4);
        assert_eq!(p.get_str("platform"), Some(std::env::consts::OS));
        assert_eq!(p.get_str("app_version"), Some(app_version()));
        assert_eq!(body.get_str("distinct_id").unwrap().len(), 32);
        assert_eq!(p.get_bool("$geoip_disable"), Some(true));
        assert_eq!(p.get_bool("$process_person_profile"), Some(false));
    }
}

#[test]
fn panic_exception_respects_consent_and_sends_only_location() {
    let path = std::env::temp_dir().join(format!(
        "uw-analytics-exc-{}.json",
        bytes_to_hex(&random_bytes(8))
    ));
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev_clone = events.clone();
    let a = Analytics::open(
        path.clone(),
        "EU",
        Box::new(move |payload, _active| {
            ev_clone.lock().unwrap().push(payload);
            None
        }),
    );
    // Opted out / no session -> nothing sent
    a.exception("src/app.rs:42");
    assert!(events.lock().unwrap().is_empty());

    // Enabled -> sends fatal $exception with source location only
    assert!(a.consent(true));
    a.exception("src/app.rs:42");
    let items = events.lock().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].get_str("event"), Some("$exception"));
    let props = items[1].get("properties").unwrap();
    assert_eq!(props.get_bool("$geoip_disable"), Some(true));
    assert_eq!(props.get_bool("$process_person_profile"), Some(false));
    let list = props.get("$exception_list").unwrap().as_array().unwrap();
    assert_eq!(list[0].get_str("value"), Some("panic at src/app.rs:42"));

    drop(items);
    drop(a);
    let _ = std::fs::remove_file(&path);
}
