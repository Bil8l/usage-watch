use crate::core::config::default_cache_dir;
use crate::json::Json;
use crate::platform::http::{request, HttpRequest, HttpResponse};
use crate::time::{format_reset_countdown, now_ms, parse_date_ms};
use crate::utils::{read_json_safe, write_json_safe};

const PROVIDERS: [(&str, &str); 3] = [
    ("codex", "Codex"),
    ("claude", "Claude"),
    ("antigravity", "Antigravity"),
];

pub fn load() -> Json {
    read_json_safe(&default_cache_dir().join("reset-index.json"))
        .filter(|data| data.as_object().is_some())
        .unwrap_or_else(Json::object)
}

pub fn poll(cache: &mut Json) -> Vec<String> {
    let mut headers = vec![("Accept".into(), "application/json".into())];
    if let Some(tag) = cache.get_str("etag").filter(|s| !s.contains(['\r', '\n'])) {
        headers.push(("If-None-Match".into(), tag.to_owned()));
    }
    let response = request(&HttpRequest {
        method: "GET".into(),
        url: "https://theresetcompany.ai/api/v1/resets.json".into(),
        headers,
        body: None,
        timeout_ms: 15000,
        reject_unauthorized: true,
        max_redirects: 0,
        max_bytes: 64 * 1024,
    });
    let alerts = apply(cache, &response, now_ms());
    write_json_safe(&default_cache_dir().join("reset-index.json"), cache);
    alerts
}

fn valid(feed: &Json) -> bool {
    feed.get_i64("version") == Some(1)
        && PROVIDERS.iter().all(|(key, _)| {
            matches!(
                feed.get(key).and_then(|p| p.get_str("status")),
                Some("announced" | "none" | "overdue" | "estimate")
            )
        })
}

fn apply(cache: &mut Json, response: &HttpResponse, now: i64) -> Vec<String> {
    let mut alerts = Vec::new();
    let mut success = response.status == 304 && cache.get("feed").is_some_and(valid);
    if let Some(feed) = response.json().filter(|d| response.ok && valid(d)) {
        let mut seen = cache.get("seen").cloned().unwrap_or_else(Json::object);
        for (key, name) in PROVIDERS {
            let item = feed.get(key).unwrap();
            if item.get_str("status") != Some("announced") {
                continue;
            }
            let next = item.get_str("next").unwrap_or_default();
            if parse_date_ms(next).is_some_and(|at| at <= now) {
                continue;
            }
            // A changed check timestamp or an edited ETA is not a new announcement.
            let source = item.get_str("next_source").unwrap_or_default();
            let id = if source.is_empty() { next } else { source };
            let id = if id.is_empty() {
                item.get("last")
                    .and_then(|l| l.get_str("day"))
                    .unwrap_or("pending")
            } else {
                id
            };
            if seen.get_str(key) == Some(id) {
                continue;
            }
            seen.set(key, id.into());
            let eta = format_reset_countdown(next, now);
            alerts.push(if eta.is_empty() {
                format!("{name} · Time pending")
            } else {
                format!("{name} · In {eta}")
            });
        }
        cache.set("seen", seen);
        cache.set("feed", feed);
        cache.set(
            "etag",
            response
                .header("etag")
                .map(Json::from)
                .unwrap_or(Json::Null),
        );
        success = true;
    }
    let delay = if success {
        cache.set("checkedAt", now.into());
        cache
            .get("feed")
            .and_then(|f| f.get_i64("check_again_after"))
            .unwrap_or(900)
            .max(60)
    } else {
        response
            .header("retry-after")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(300)
            .max(60)
    };
    cache.set("failed", (!success).into());
    cache.set(
        "nextCheck",
        now.saturating_add(delay.saturating_mul(1000)).into(),
    );
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_obj;
    fn reply(status: &str, source: &str) -> HttpResponse {
        let feed = json_obj! {
            "version" => 1_i64, "check_again_after" => 300_i64,
            "codex" => json_obj! { "status" => status, "next_source" => source, "next" => "2030-01-01T00:00:00Z" },
            "claude" => json_obj! { "status" => "none" },
            "antigravity" => json_obj! { "status" => "overdue" }
        };
        HttpResponse {
            status: 200,
            ok: true,
            error: None,
            body: feed.to_string().into_bytes(),
            headers: vec![("ETag".into(), "abc".into())],
        }
    }

    #[test]
    fn only_new_announcements_notify_even_after_restart() {
        let mut cache = Json::object();
        assert!(apply(&mut cache, &reply("estimate", "a"), 1).is_empty());
        assert_eq!(apply(&mut cache, &reply("announced", "a"), 2).len(), 1);
        let mut cache = Json::parse(&cache.to_string()).unwrap();
        assert!(apply(&mut cache, &reply("announced", "a"), 3).is_empty());
        assert_eq!(apply(&mut cache, &reply("announced", "b"), 4).len(), 1);
        assert!(apply(&mut cache, &reply("announced", "c"), 2_000_000_000_000).is_empty());
    }

    #[test]
    fn conditional_requests_and_outages_keep_last_feed() {
        let mut cache = Json::object();
        let mut r = reply("announced", "a");
        apply(&mut cache, &r, 1);
        assert_eq!(cache.get_str("etag"), Some("abc"));
        r.status = 304;
        r.ok = false;
        r.body.clear();
        assert!(apply(&mut cache, &r, 2).is_empty());
        assert_eq!(cache.get_i64("nextCheck"), Some(300002));
        r.status = 429;
        r.headers.push(("Retry-After".into(), "1200".into()));
        assert!(apply(&mut cache, &r, 3).is_empty());
        assert_eq!(cache.get_i64("nextCheck"), Some(1200003));
        assert_eq!(cache.get_i64("checkedAt"), Some(2));
        assert!(valid(cache.get("feed").unwrap()));
    }
}
