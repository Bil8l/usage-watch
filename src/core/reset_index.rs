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

const FRESH_AUTO_RESET_MS: i64 = 24 * 60 * 60 * 1000;
const FRESH_BANKED_RESET_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const IDLE_POLL_CAP_SECS: i64 = 90;
const ACTIVE_POLL_CAP_SECS: i64 = 60;

pub fn effective_next_check(cache: &Json, now: i64) -> i64 {
    let raw = cache.get_i64("nextCheck").unwrap_or(0);
    if raw <= 0 || cache.get_bool("failed") == Some(true) {
        return raw;
    }
    let cap_secs = if cache
        .get("feed")
        .is_some_and(|f| has_active_watch(f, now))
    {
        ACTIVE_POLL_CAP_SECS
    } else {
        IDLE_POLL_CAP_SECS
    };
    raw.min(now.saturating_add(cap_secs.saturating_mul(1000)))
}

fn has_active_watch(feed: &Json, now: i64) -> bool {
    PROVIDERS.iter().any(|(key, _)| {
        feed.get(key).is_some_and(|item| {
            matches!(item.get_str("status"), Some("announced" | "overdue"))
                || item
                    .get("claim")
                    .filter(|c| c.as_object().is_some())
                    .is_some_and(|c| {
                        let until = c.get_str("until").unwrap_or_default();
                        !parse_date_ms(until).is_some_and(|at| at <= now)
                    })
        })
    })
}

fn record_first_seen(map: &mut Json, key: &str, id: &str, now: i64) {
    if map.get(key).and_then(|v| v.get_str("id")) != Some(id) {
        let mut rec = Json::object();
        rec.set("id", id.into());
        rec.set("at", now.into());
        map.set(key, rec);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Announced,
    Claimable,
    Landed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetAlert {
    pub kind: AlertKind,
    pub message: String,
}

pub fn format_notification(alerts: &[ResetAlert]) -> Option<(&'static str, String)> {
    if alerts.is_empty() {
        return None;
    }
    let first = alerts[0].kind;
    let title = if alerts.iter().all(|a| a.kind == first) {
        match first {
            AlertKind::Announced => "Provider reset announced",
            AlertKind::Claimable => "Provider reset ready to claim",
            AlertKind::Landed => "Provider limits reset",
        }
    } else {
        "Provider reset update"
    };
    let body = alerts
        .iter()
        .map(|a| a.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some((title, body))
}

pub fn load() -> Json {
    read_json_safe(&default_cache_dir().join("reset-index.json"))
        .filter(|data| data.as_object().is_some())
        .unwrap_or_else(Json::object)
}

pub fn poll(cache: &mut Json) -> Vec<ResetAlert> {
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

fn last_id(last: &Json) -> Option<String> {
    let day = last.get_str("day").unwrap_or_default();
    let source = last.get_str("source").unwrap_or_default();
    let at = last.get_str("at").unwrap_or_default();
    if !day.is_empty() && !source.is_empty() {
        Some(format!("{day}|{source}"))
    } else if !source.is_empty() {
        Some(source.to_owned())
    } else if !at.is_empty() {
        Some(at.to_owned())
    } else if !day.is_empty() {
        Some(day.to_owned())
    } else {
        None
    }
}

fn is_fresh_landed(last: &Json, prev_id: Option<&str>, now: i64) -> bool {
    let max_age = if last.get_str("type") == Some("banked") {
        FRESH_BANKED_RESET_MS
    } else {
        FRESH_AUTO_RESET_MS
    };
    // Guard against feed corrections rolling back to an earlier calendar day.
    if let (Some(day), Some(prev)) = (last.get_str("day"), prev_id) {
        let prev_day = prev.split('|').next().unwrap_or("");
        if prev_day.len() == 10 && day.len() == 10 && day < prev_day {
            return false;
        }
    }
    if let Some(at) = last.get_str("at").and_then(parse_date_ms) {
        return now.saturating_sub(at) <= max_age;
    }
    if let Some(day) = last.get_str("day") {
        let end_of_day = format!("{day}T23:59:59Z");
        if let Some(eod) = parse_date_ms(&end_of_day) {
            return now.saturating_sub(eod) <= max_age;
        }
    }
    true
}

fn apply(cache: &mut Json, response: &HttpResponse, now: i64) -> Vec<ResetAlert> {
    let mut alerts = Vec::new();
    let mut success = response.status == 304 && cache.get("feed").is_some_and(valid);
    if let Some(feed) = response.json().filter(|d| response.ok && valid(d)) {
        let prev_feed = cache.get("feed").cloned();
        let had_baseline = cache.get("seenLast").and_then(Json::as_object).is_some()
            || prev_feed.is_some();
        let mut seen = cache.get("seen").cloned().unwrap_or_else(Json::object);
        let mut seen_claim = cache.get("seenClaim").cloned().unwrap_or_else(Json::object);
        let mut seen_last = cache.get("seenLast").cloned().unwrap_or_else(Json::object);
        let mut announced_first = cache
            .get("announcedFirstSeen")
            .cloned()
            .unwrap_or_else(Json::object);
        let mut claim_first = cache
            .get("claimFirstSeen")
            .cloned()
            .unwrap_or_else(Json::object);
        if let Some(prev) = prev_feed.as_ref() {
            for (key, _) in PROVIDERS {
                if seen_last.get_str(key).is_none() {
                    if let Some(id) = prev.get(key).and_then(|p| p.get("last")).and_then(last_id) {
                        seen_last.set(key, id.into());
                    }
                }
            }
        }
        for (key, name) in PROVIDERS {
            let item = feed.get(key).unwrap();
            let status = item.get_str("status").unwrap_or("none");
            if status == "announced" {
                let next = item.get_str("next").unwrap_or_default();
                let source = item.get_str("next_source").unwrap_or_default();
                let id = if source.is_empty() { next } else { source };
                let id = if id.is_empty() {
                    item.get("last")
                        .and_then(|l| l.get_str("day"))
                        .unwrap_or("pending")
                } else {
                    id
                };
                record_first_seen(&mut announced_first, key, id, now);
                if !parse_date_ms(next).is_some_and(|at| at <= now) {
                    // A changed check timestamp or an edited ETA is not a new announcement.
                    if seen.get_str(key) != Some(id) {
                        seen.set(key, id.into());
                        let eta = format_reset_countdown(next, now);
                        alerts.push(ResetAlert {
                            kind: AlertKind::Announced,
                            message: if eta.is_empty() {
                                format!("{name} · Time pending")
                            } else {
                                format!("{name} · In {eta}")
                            },
                        });
                    }
                }
            } else {
                announced_first.set(key, Json::Null);
            }

            let mut claim_alerted = false;
            let mut has_active_claim = false;
            if let Some(claim) = item.get("claim").filter(|c| c.as_object().is_some()) {
                let until = claim.get_str("until").unwrap_or_default();
                let expired = parse_date_ms(until).is_some_and(|at| at <= now);
                if !expired {
                    has_active_claim = true;
                    let claim_src = claim
                        .get_str("source")
                        .or_else(|| claim.get_str("url"))
                        .unwrap_or_default();
                    let id = if !until.is_empty() && !claim_src.is_empty() {
                        format!("{until}|{claim_src}")
                    } else if !until.is_empty() {
                        until.to_owned()
                    } else if !claim_src.is_empty() {
                        claim_src.to_owned()
                    } else {
                        "claim".to_owned()
                    };
                    record_first_seen(&mut claim_first, key, &id, now);
                    if seen_claim.get_str(key) != Some(id.as_str()) {
                        seen_claim.set(key, id.into());
                        claim_alerted = true;
                        let eta = format_reset_countdown(until, now);
                        alerts.push(ResetAlert {
                            kind: AlertKind::Claimable,
                            message: if eta.is_empty() {
                                format!("{name} · Claim reset")
                            } else {
                                format!("{name} · Claim within {eta}")
                            },
                        });
                    }
                }
            }
            if !has_active_claim {
                claim_first.set(key, Json::Null);
            }

            if let Some(last) = item.get("last").filter(|l| l.as_object().is_some()) {
                if let Some(id) = last_id(last) {
                    let prev_id = seen_last.get_str(key).map(str::to_owned);
                    if prev_id.as_deref() != Some(id.as_str()) {
                        seen_last.set(key, id.into());
                        if had_baseline
                            && !claim_alerted
                            && is_fresh_landed(last, prev_id.as_deref(), now)
                        {
                            let message = if last.get_str("type") == Some("banked") {
                                format!("{name} · Banked reset available")
                            } else {
                                format!("{name} · Limits were reset")
                            };
                            alerts.push(ResetAlert {
                                kind: AlertKind::Landed,
                                message,
                            });
                        }
                    }
                }
            }
        }
        cache.set("seen", seen);
        cache.set("seenClaim", seen_claim);
        cache.set("seenLast", seen_last);
        cache.set("announcedFirstSeen", announced_first);
        cache.set("claimFirstSeen", claim_first);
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
        let feed_ref = cache.get("feed");
        let cap = if feed_ref.is_some_and(|f| has_active_watch(f, now)) {
            ACTIVE_POLL_CAP_SECS
        } else {
            IDLE_POLL_CAP_SECS
        };
        feed_ref
            .and_then(|f| f.get_i64("check_again_after"))
            .unwrap_or(900)
            .clamp(60, cap)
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

    fn feed_reply(codex: Json, claude: Json, antigravity: Json) -> HttpResponse {
        let feed = json_obj! {
            "version" => 1_i64,
            "check_again_after" => 900_i64,
            "codex" => codex,
            "claude" => claude,
            "antigravity" => antigravity
        };
        HttpResponse {
            status: 200,
            ok: true,
            error: None,
            body: feed.to_string().into_bytes(),
            headers: vec![("ETag".into(), "tag1".into())],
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
    fn unannounced_landed_reset_notifies_once_and_not_on_cold_start() {
        let now_dec28 = parse_date_ms("2026-12-28T21:14:00Z").unwrap();
        let baseline = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-24T12:00:00Z",
                    "day" => "2026-12-24",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/1"
                }
            },
        );
        let updated = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-28T21:11:06Z",
                    "day" => "2026-12-28",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/2"
                }
            },
        );
        // Cold start seeds seenLast silently even when a reset is recent.
        let mut fresh_cache = Json::object();
        assert!(apply(&mut fresh_cache, &updated, now_dec28).is_empty());

        // Steady-state transition from Dec 24 -> Dec 28 notifies once and survives restart.
        let mut cache = Json::object();
        assert!(apply(&mut cache, &baseline, now_dec28 - 900_000).is_empty());
        let alerts = apply(&mut cache, &updated, now_dec28);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, AlertKind::Landed);
        assert_eq!(alerts[0].message, "Antigravity · Limits were reset");
        let (title, body) = format_notification(&alerts).unwrap();
        assert_eq!(title, "Provider limits reset");
        assert_eq!(body, "Antigravity · Limits were reset");

        // Persisted across restart — no duplicate alert.
        let mut reloaded = Json::parse(&cache.to_string()).unwrap();
        assert!(apply(&mut reloaded, &updated, now_dec28 + 900_000).is_empty());

        // Tweaking `at` with the same day + source does not duplicate.
        let tweaked_at = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-28T21:11:09Z",
                    "day" => "2026-12-28",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/2"
                }
            },
        );
        assert!(apply(&mut reloaded, &tweaked_at, now_dec28 + 1_800_000).is_empty());

        // A second distinct reset on the same day alerts.
        let second_same_day = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-28T22:00:00Z",
                    "day" => "2026-12-28",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/3"
                }
            },
        );
        assert_eq!(
            apply(&mut reloaded, &second_same_day, now_dec28 + 3_600_000).len(),
            1
        );
    }

    #[test]
    fn upgrade_from_legacy_cache_without_seen_last_still_alerts_on_new_reset() {
        let now_dec28 = parse_date_ms("2026-12-28T21:14:00Z").unwrap();
        // Legacy cache: has `feed` with Dec 24, `seen: {}`, no `seenLast`.
        let mut legacy_cache = json_obj! {
            "seen" => Json::object(),
            "feed" => json_obj! {
                "version" => 1_i64,
                "codex" => json_obj! { "status" => "none" },
                "claude" => json_obj! { "status" => "none" },
                "antigravity" => json_obj! {
                    "status" => "none",
                    "last" => json_obj! {
                        "at" => "2026-12-24T12:00:00Z",
                        "day" => "2026-12-24",
                        "type" => "automatic",
                        "source" => "https://x.com/_mohansolo/status/1"
                    }
                }
            }
        };
        let updated = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-28T21:11:06Z",
                    "day" => "2026-12-28",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/2"
                }
            },
        );
        let alerts = apply(&mut legacy_cache, &updated, now_dec28);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, AlertKind::Landed);
    }

    #[test]
    fn banked_and_claimable_resets_notify_without_duplicates_and_ignore_stale_corrections() {
        let now = parse_date_ms("2026-12-28T21:00:00Z").unwrap();
        let baseline = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => Json::Null,
                    "day" => "2026-12-21",
                    "type" => "banked",
                    "source" => "https://support.claude.com/en/articles/19096155"
                }
            },
            json_obj! { "status" => "none" },
        );
        let mut cache = Json::object();
        assert!(apply(&mut cache, &baseline, now - 900_000).is_empty());

        // New day-only banked reset reusing the same support URL alerts.
        let banked = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => Json::Null,
                    "day" => "2026-12-28",
                    "type" => "banked",
                    "source" => "https://support.claude.com/en/articles/19096155"
                }
            },
            json_obj! { "status" => "none" },
        );
        let alerts = apply(&mut cache, &banked, now);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].message, "Claude · Banked reset available");

        // Active claim + matching new last produces only one alert for that provider.
        let claimable = feed_reply(
            json_obj! {
                "status" => "none",
                "claim" => json_obj! { "until" => "2026-12-30T21:00:00Z" },
                "last" => json_obj! {
                    "at" => "2026-12-28T20:55:00Z",
                    "day" => "2026-12-28",
                    "type" => "banked",
                    "source" => "https://x.com/thsottiaux/status/99"
                }
            },
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
        );
        let alerts = apply(&mut cache, &claimable, now);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, AlertKind::Claimable);
        assert!(alerts[0].message.starts_with("Codex · Claim within"));

        // Stale historical correction (> 24h old automatic reset) does not alert.
        let stale_edit = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! {
                "status" => "none",
                "last" => json_obj! {
                    "at" => "2026-12-20T10:00:00Z",
                    "day" => "2026-12-20",
                    "type" => "automatic",
                    "source" => "https://x.com/_mohansolo/status/old-fixed"
                }
            },
        );
        assert!(apply(&mut cache, &stale_edit, now).is_empty());
    }

    #[test]
    fn conditional_requests_and_outages_keep_last_feed() {
        let mut cache = Json::object();
        let mut r = reply("announced", "a");
        apply(&mut cache, &r, 1);
        assert_eq!(cache.get_str("etag"), Some("abc"));
        // Announced/overdue caps conditional polling at 60s and records first-seen timestamp.
        assert_eq!(cache.get_i64("nextCheck"), Some(60001));
        assert_eq!(
            cache
                .get("announcedFirstSeen")
                .and_then(|m| m.get("codex"))
                .and_then(|c| c.get_i64("at")),
            Some(1)
        );
        r.status = 304;
        r.ok = false;
        r.body.clear();
        assert!(apply(&mut cache, &r, 2).is_empty());
        assert_eq!(cache.get_i64("nextCheck"), Some(60002));
        // Idle feed caps at 90s instead of waiting 15 minutes blind.
        let idle = feed_reply(
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
            json_obj! { "status" => "none" },
        );
        assert!(apply(&mut cache, &idle, 10).is_empty());
        assert_eq!(cache.get_i64("nextCheck"), Some(90010));
        // Rate limit Retry-After is strictly respected without cap.
        r.status = 429;
        r.headers.push(("Retry-After".into(), "1200".into()));
        assert!(apply(&mut cache, &r, 12).is_empty());
        assert_eq!(cache.get_i64("nextCheck"), Some(1200012));
        assert_eq!(effective_next_check(&cache, 12), 1200012);
        assert_eq!(cache.get_i64("checkedAt"), Some(10));
        assert!(valid(cache.get("feed").unwrap()));

        // Stale pre-upgrade 15m nextCheck on a healthy cache is clamped to 90s on startup.
        let mut stale_legacy = cache.clone();
        stale_legacy.set("failed", false.into());
        stale_legacy.set("nextCheck", 900_012i64.into());
        assert_eq!(effective_next_check(&stale_legacy, 12), 90_012);
    }
}
