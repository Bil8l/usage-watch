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
    OptIn,
    FirstReading,
    ActiveDay,
    Updated,
    Failed,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::OptIn => "analytics_opt_in",
            Self::FirstReading => "first_useful_display",
            Self::ActiveDay => "visible_usage_day",
            Self::Updated => "update_succeeded",
            Self::Failed => "update_failed",
        }
    }
}

struct Session {
    id: String,
    day: String,
    active: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

type SendEvent = Box<dyn Fn(Json, Arc<AtomicBool>) + Send + Sync>;

pub struct Analytics {
    path: PathBuf,
    session: Mutex<Option<Session>>,
    send: SendEvent,
    region: &'static str,
}

impl Analytics {
    pub fn new() -> Self {
        let token = option_env!("UW_POSTHOG_TOKEN").unwrap_or("");
        let (region, url) = match option_env!("UW_POSTHOG_REGION") {
            Some("EU") => ("EU", "https://eu.i.posthog.com/i/v0/e/"),
            Some("US") => ("US", "https://us.i.posthog.com/i/v0/e/"),
            _ => ("", ""),
        };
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
                let _ = std::thread::Builder::new()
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
                    });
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
                day: j.get_str("day").unwrap_or("").into(),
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
            &json_obj! {"consent"=>true,"region"=>self.region,"id"=>session.id.clone(),"day"=>session.day.clone()},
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
            day: String::new(),
            active: Arc::new(AtomicBool::new(true)),
        };
        if !self.save(&s) {
            return false;
        }
        if manual {
            self.emit(&s, Event::OptIn);
        }
        *guard = Some(s);
        true
    }

    pub fn display(&self, day: &str) {
        if crate::time::parse_ymd_strict(day).is_none() {
            return;
        }
        let mut guard = self.session.lock().unwrap();
        if let Some(s) = guard.as_mut() {
            if day <= s.day.as_str() {
                return;
            }
            let first = s.day.is_empty();
            s.day = day.into();
            if !self.save(s) {
                return;
            }
            if first {
                self.emit(s, Event::FirstReading);
            }
            self.emit(s, Event::ActiveDay);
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
fn consent_and_daily_limits_survive_restart_without_retrying_offline_events() {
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
            Box::new(move |payload, active| events.lock().unwrap().push((payload, active))),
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
    std::fs::remove_file(&path).unwrap();
    let items = events.lock().unwrap();
    assert_eq!(items.len(), 6);
    for (body, active) in items.iter() {
        assert!(!active.load(Ordering::Acquire));
        assert_eq!(body.as_object().unwrap().len(), 3);
        let p = body.get("properties").unwrap();
        assert_eq!(p.as_object().unwrap().len(), 4);
        assert_eq!(body.get_str("distinct_id").unwrap().len(), 32);
        assert_eq!(p.get_bool("$geoip_disable"), Some(true));
        assert_eq!(p.get_bool("$process_person_profile"), Some(false));
    }
}
