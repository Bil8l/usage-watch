use crate::core::engine::{PollOpts, QuotaEngine};
use crate::time::{format_reset_countdown, now_ms, to_timestamp_ms_str};

pub fn run_cli_probe(args: &[String]) -> i32 {
    let force = args.iter().any(|a| a == "--force");
    let json_out = args.iter().any(|a| a == "--json");

    let engine = QuotaEngine::new(true);
    let snap = engine.poll(PollOpts {
        force,
        allow_cli_fallbacks: force,
    });

    if json_out {
        println!("{}", snap.to_string_pretty());
        return 0;
    }

    let now = now_ms();
    let duration = snap.get_i64("durationMs").unwrap_or(0);
    let providers = snap
        .get("providers")
        .and_then(|v| v.as_array())
        .unwrap_or(&[]);

    println!(
        "Usage Watch probe ({}ms) — {} provider(s) detected:\n",
        duration,
        providers.len()
    );

    let activity = snap.get("activity");

    for p in providers {
        let name = p.get_str("name").unwrap_or("Provider");
        let plan = p.get_str("plan").unwrap_or("");
        let status = p.get_str("status").unwrap_or("unknown");
        let status_detail = p.get_str("statusDetail").unwrap_or("");
        let tag = if status == "live" {
            "LIVE".to_string()
        } else if !status_detail.is_empty() {
            format!("{} ({})", status.to_ascii_uppercase(), status_detail)
        } else {
            status.to_ascii_uppercase()
        };

        let ptype = p
            .get_str("providerType")
            .or_else(|| p.get_str("id"))
            .unwrap_or("");
        let act = activity.and_then(|a| a.get(ptype));
        let working = act
            .and_then(|a| a.get_bool("working"))
            .unwrap_or(false)
            && {
                let active_keys = act
                    .and_then(|a| a.get("activeAccountKeys"))
                    .and_then(|v| v.as_array());
                if let (Some(keys), Some(ak)) = (active_keys, p.get_str("accountKey")) {
                    if !keys.is_empty() && !ak.is_empty() {
                        let ak_low = ak.to_ascii_lowercase();
                        keys.iter().any(|k| k.as_str() == Some(ak_low.as_str()))
                    } else {
                        p.get_bool("isActiveAccount") != Some(false)
                    }
                } else {
                    p.get_bool("isActiveAccount") != Some(false)
                }
            };
        let work_tag = if working {
            let det = act.and_then(|a| a.get_str("detail")).unwrap_or("");
            if !det.is_empty() {
                format!("  ● WORKING ({})", det)
            } else {
                "  ● WORKING".to_string()
            }
        } else {
            String::new()
        };

        let ticket = match p.get("resetCredits") {
            Some(rc) if rc.get_i64("available").unwrap_or(0) > 0 => {
                let avail = rc.get_i64("available").unwrap_or(0);
                let applicable = rc.get_i64("applicable").unwrap_or(0);
                let mut parts = vec![format!("Reset ticket x{}", avail)];
                if applicable > 0 {
                    parts.push("ready".to_string());
                }
                if let Some(exp_iso) = rc.get_str("expiresAt") {
                    let exp_str = format_reset_countdown(exp_iso, now);
                    if !exp_str.is_empty() {
                        let warn = to_timestamp_ms_str(exp_iso)
                            .map(|ms| ms - now <= 24 * 3600 * 1000)
                            .unwrap_or(false);
                        parts.push(format!("{}{}", if warn { "EXPIRING " } else { "" }, exp_str));
                    }
                }
                format!("  [{}]", parts.join(" · "))
            }
            _ => String::new(),
        };

        let sub_tag = match p.get("subscription") {
            Some(sub) if sub.is_object() => {
                if sub.get_str("status") == Some("past_due") {
                    "  [PAYMENT DUE]".to_string()
                } else if let Some(ends_at) = sub.get_str("endsAt") {
                    format!(
                        "  [{} · {} left]",
                        sub.get_str("label").unwrap_or(""),
                        format_reset_countdown(ends_at, now)
                    )
                } else {
                    format!("  [{}]", sub.get_str("label").unwrap_or(""))
                }
            }
            _ => String::new(),
        };

        println!(
            "[{}] {}  <{}>{}{}{}",
            name, plan, tag, work_tag, ticket, sub_tag
        );

        if let Some(sections) = p.get("sections").and_then(|v| v.as_array()) {
            for s in sections {
                if let Some(label) = s.get_str("label") {
                    if !label.is_empty() {
                        println!("  {}", label);
                    }
                }
                if let Some(buckets) = s.get("buckets").and_then(|v| v.as_array()) {
                    for b in buckets {
                        let label = b.get_str("label").unwrap_or("");
                        let val = if b.get_bool("pendingSync") == Some(true) {
                            if b.get_i64("lastVerifiedAt").is_some() {
                                format!("{}% left (last seen)", b.get_f64("remainingPct").unwrap_or(0.0))
                            } else {
                                "Unavailable".to_string()
                            }
                        } else if b.get_bool("unlimited") == Some(true) {
                            "Unlimited".to_string()
                        } else if let Some(rem) = b.get_f64("remainingPct") {
                            format!("{}% left", rem)
                        } else {
                            "Active".to_string()
                        };

                        let rst = if let Some(ra) = b.get_str("resetAt") {
                            format!("resets in {}", format_reset_countdown(ra, now))
                        } else if let Some(eta) = b.get("rate").and_then(|r| r.get_str("compactEta")) {
                            format!("est {}", eta)
                        } else {
                            String::new()
                        };

                        let mut extra_parts: Vec<&str> = Vec::new();
                        if let Some(s) = b.get_str("blockedBy").filter(|s| !s.is_empty()) {
                            extra_parts.push(s);
                        }
                        if let Some(s) = b.get_str("detail").filter(|s| !s.is_empty()) {
                            extra_parts.push(s);
                        }
                        if let Some(s) = b
                            .get("rate")
                            .and_then(|r| r.get_str("shortNote"))
                            .filter(|s| !s.is_empty())
                        {
                            extra_parts.push(s);
                        }
                        let extra = extra_parts.join(" · ");
                        println!("    - {:<18} {:<12} {:<18} {}", label, val, rst, extra);
                    }
                }
            }
        }
        println!();
    }

    0
}
