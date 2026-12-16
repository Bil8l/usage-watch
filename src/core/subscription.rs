//! Subscription & Payment-Due Resolver.
//!
//! Normalizes provider subscription/billing-cycle metadata from live APIs and
//! optional user-configured renewal dates so the HUD can show:
//! - How much time remains in the current billing period / subscription
//! - Whether the plan auto-renews, ends/deactivates, or is in trial
//! - Immediate overdue / past-due payment alerts with HTTPS-validated invoice links
//!
//! Honest data only: never fabricates billing dates when neither the API nor
//! the user supplies one, and marks anniversary-derived dates as `estimated: true`.

use std::collections::HashMap;

use crate::json::Json;
use crate::json_obj;
use crate::time::{
    add_utc_months_clamped, format_duration_ms, format_iso_utc, parse_date_ms, parse_ymd_strict,
    to_iso_string_json, to_timestamp_ms_str, utc_ms_from_ymdhms, ymdhms_from_utc_ms,
};
use crate::utils::sanitize_https_url;

pub const SOON_THRESHOLD_MS: i64 = 5 * 24 * 3600 * 1000;
pub const URGENT_THRESHOLD_MS: i64 = 24 * 3600 * 1000;

const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn default_billing_url(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "antigravity" => Some("https://one.google.com/settings"),
        "claude" => Some("https://claude.ai/settings/billing"),
        "codex" => Some("https://chatgpt.com/#settings/Subscription"),
        "copilot" => Some("https://github.com/settings/billing"),
        "cursor" => Some("https://www.cursor.com/settings"),
        _ => None,
    }
}

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) | Some(Json::Bool(false)) => false,
        Some(Json::Bool(true)) => true,
        Some(Json::Num(n)) => n.is_finite() && *n != 0.0,
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

#[cfg(windows)]
mod local_tz {
    use std::ffi::c_void;

    #[repr(C)]
    struct SystemTime {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToTzSpecificLocalTime(
            lp_time_zone_information: *const c_void,
            lp_universal_time: *const SystemTime,
            lp_local_time: *mut SystemTime,
        ) -> i32;
    }

    /// Converts a UTC timestamp into local `(year, month 1..=12, day 1..=31)` using
    /// Windows time zone rules (including DST for that exact instant).
    pub fn utc_ms_to_local_ymd(epoch_ms: i64) -> Option<(i64, u32, u32)> {
        let (y, m, d, h, mi, s, ms) = crate::time::ymdhms_from_utc_ms(epoch_ms);
        if !(1601..=30827).contains(&y) {
            return None;
        }
        let utc = SystemTime {
            w_year: y as u16,
            w_month: m as u16,
            w_day_of_week: 0,
            w_day: d as u16,
            w_hour: h as u16,
            w_minute: mi as u16,
            w_second: s as u16,
            w_milliseconds: ms as u16,
        };
        let mut local = SystemTime {
            w_year: 0,
            w_month: 0,
            w_day_of_week: 0,
            w_day: 0,
            w_hour: 0,
            w_minute: 0,
            w_second: 0,
            w_milliseconds: 0,
        };
        let ok = unsafe {
            SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local)
        };
        if ok != 0 {
            Some((local.w_year as i64, local.w_month as u32, local.w_day as u32))
        } else {
            None
        }
    }
}

/// Returns UTC midnight (ms) for the local calendar day of `now`.
/// Matches JS `billing_dates.js::calendarDay(now)`:
/// `const local = new Date(now); return Date.UTC(local.getFullYear(), local.getMonth(), local.getDate());`
fn calendar_day(now: i64) -> i64 {
    #[cfg(windows)]
    if let Some((ly, lm, ld)) = local_tz::utc_ms_to_local_ymd(now) {
        return utc_ms_from_ymdhms(ly, lm, ld, 0, 0, 0, 0);
    }
    let (y, m, d, _, _, _, _) = ymdhms_from_utc_ms(now);
    utc_ms_from_ymdhms(y, m, d, 0, 0, 0, 0)
}

/// Given a subscription start timestamp (e.g. Stripe `subscription_created_at`),
/// finds the next monthly anniversary strictly after `now` (and the start of
/// that current billing period). Clamps day 29-31 to month end like Stripe.
///
/// Returns `(period_start_iso, ends_at_iso)`.
pub fn compute_monthly_anniversary_window(created_iso: &str, now: i64) -> Option<(String, String)> {
    let start_ms = to_timestamp_ms_str(created_iso)?;
    let (ay, am, anchor_day, _, _, _, _) = ymdhms_from_utc_ms(start_ms);
    let (ny, nm, _, _, _, _, _) = ymdhms_from_utc_ms(now);

    let mut offset: i64 = 1;
    let approx_months = (ny - ay) * 12 + (nm as i64 - am as i64);
    if approx_months > 1 {
        offset = approx_months;
    }

    let mut next_ms = add_utc_months_clamped(start_ms, offset, Some(anchor_day));
    while next_ms <= now {
        offset += 1;
        next_ms = add_utc_months_clamped(start_ms, offset, Some(anchor_day));
    }
    let prev_ms = add_utc_months_clamped(start_ms, offset - 1, Some(anchor_day));
    Some((format_iso_utc(prev_ms), format_iso_utc(next_ms)))
}

fn parse_exact_ymd(input: &str) -> Option<(i64, u32, u32)> {
    let b = input.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    parse_ymd_strict(input)
}

/// Resolves a manual billing-date configuration (`purchaseDate` or `dueDate`,
/// `cycle` in `monthly | yearly | once`, `autoRenew`) into a normalized billing
/// window relative to `now`.
pub fn resolve_manual_date_window(manual_cfg: &Json, now: i64) -> Option<Json> {
    if !manual_cfg.is_object() {
        return None;
    }

    let cycle = match manual_cfg.get_str("cycle") {
        Some("monthly") => "monthly",
        Some("yearly") => "yearly",
        Some("once") => "once",
        _ => "monthly",
    };

    let purchased = cycle != "once" && is_truthy(manual_cfg.get("purchaseDate"));
    let input = if purchased {
        manual_cfg.get_str("purchaseDate")?
    } else {
        manual_cfg.get_str("dueDate")?
    };

    let (ay, am, ad) = parse_exact_ymd(input)?;
    let anchor_ms = utc_ms_from_ymdhms(ay, am, ad, 23, 59, 59, 0);

    let today = calendar_day(now);
    let months: i64 = if cycle == "yearly" { 12 } else { 1 };
    let auto_renew = cycle != "once" && manual_cfg.get("autoRenew") != Some(&Json::Bool(false));

    // A purchase always covers one full cycle, even with renewal switched off.
    let mut offset: i64 = if purchased { months } else { 0 };
    if auto_renew {
        let (cy, cm, _, _, _, _, _) = ymdhms_from_utc_ms(today);
        let elapsed = (cy - ay) * 12 + (cm as i64 - am as i64);
        offset = offset.max(elapsed.div_euclid(months) * months);
        if add_utc_months_clamped(anchor_ms, offset, None) < today {
            offset += months;
        }
    }

    let end_ms = add_utc_months_clamped(anchor_ms, offset, None);
    let status = if end_ms < today {
        "expired"
    } else if auto_renew {
        "active"
    } else {
        "canceling"
    };
    let period_start = if cycle == "once" {
        None
    } else {
        Some(format_iso_utc(add_utc_months_clamped(
            anchor_ms,
            offset - months,
            None,
        )))
    };

    Some(json_obj! {
        "status" => status,
        "endsAt" => format_iso_utc(end_ms),
        "periodStart" => period_start,
        "billingPeriod" => cycle,
        "willRenew" => auto_renew,
        "estimated" => false,
        "source" => "manual",
    })
}

pub fn infer_billing_period_from_span(
    period_start: Option<&str>,
    ends_at: Option<&str>,
) -> Option<&'static str> {
    let start_ms = to_timestamp_ms_str(period_start?)?;
    let end_ms = to_timestamp_ms_str(ends_at?)?;
    if end_ms <= start_ms {
        return None;
    }
    let days = (end_ms - start_ms) as f64 / (24.0 * 3600.0 * 1000.0);
    if (6.0..=8.0).contains(&days) {
        Some("weekly")
    } else if (27.0..=33.0).contains(&days) {
        Some("monthly")
    } else if (355.0..=375.0).contains(&days) {
        Some("yearly")
    } else {
        None
    }
}

fn format_short_month_day(iso: &str) -> String {
    let Some(ms) = parse_date_ms(iso) else {
        return String::new();
    };
    let (_, m, d, _, _, _, _) = ymdhms_from_utc_ms(ms);
    let month_name = SHORT_MONTHS
        .get(m.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("");
    if month_name.is_empty() {
        String::new()
    } else {
        format!("{} {}", month_name, d)
    }
}

fn format_full_date(iso: &str) -> String {
    let Some(ms) = parse_date_ms(iso) else {
        return String::new();
    };
    let (y, m, d, _, _, _, _) = ymdhms_from_utc_ms(ms);
    let month_name = SHORT_MONTHS
        .get(m.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("");
    if month_name.is_empty() {
        String::new()
    } else {
        format!("{} {}, {}", month_name, d, y)
    }
}

fn format_cycle_word(billing_period: Option<&str>) -> &'static str {
    match billing_period {
        Some("weekly") => "Weekly",
        Some("monthly") => "Monthly",
        Some("yearly") => "Yearly",
        Some("once") => "One-time",
        _ => "",
    }
}

/// Compute final urgency, remainingMs, HUD label, and tooltip detail on a
/// normalized subscription descriptor.
pub fn finalize_subscription(raw: &Json, provider_id: Option<&str>, now: i64) -> Option<Json> {
    if !raw.is_object() {
        return None;
    }

    let ends_at = raw.get("endsAt").and_then(to_iso_string_json);
    let period_start = raw.get("periodStart").and_then(to_iso_string_json);
    let grace_period_end = raw.get("gracePeriodEnd").and_then(to_iso_string_json);
    let ends_ms = ends_at.as_deref().and_then(to_timestamp_ms_str);
    let start_ms = period_start.as_deref().and_then(to_timestamp_ms_str);
    let manual = raw.get_str("source") == Some("manual");

    let remaining_ms = match ends_ms {
        None => None,
        Some(ems) => {
            if manual {
                let ymd_ms = ends_at
                    .as_deref()
                    .and_then(|s| s.get(0..10))
                    .and_then(parse_date_ms);
                ymd_ms.map(|d| d - calendar_day(now))
            } else {
                Some(ems - now)
            }
        }
    };

    let mut status = raw
        .get_str("status")
        .filter(|s| !s.is_empty())
        .unwrap_or("active")
        .to_string();
    if !manual
        && status != "past_due"
        && status != "expired"
        && remaining_ms.is_some_and(|r| r <= 0)
    {
        status = "expired".to_string();
    }

    let will_renew = raw.get_bool("willRenew");
    let billing_period = raw
        .get_str("billingPeriod")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            infer_billing_period_from_span(period_start.as_deref(), ends_at.as_deref())
                .map(str::to_string)
        });
    let estimated = is_truthy(raw.get("estimated"));
    let source = if manual { "manual" } else { "api" };
    let action_url = sanitize_https_url(raw.get_str("actionUrl"))
        .or_else(|| provider_id.and_then(default_billing_url).map(str::to_string));

    let urgency = if status == "past_due" || status == "expired" {
        "overdue"
    } else if remaining_ms.is_some_and(|r| r <= URGENT_THRESHOLD_MS) {
        "urgent"
    } else if remaining_ms.is_some_and(|r| r <= SOON_THRESHOLD_MS) {
        "soon"
    } else {
        "normal"
    };

    let period_pct_remaining = match (start_ms, ends_ms) {
        (Some(sms), Some(ems)) if ems > sms => {
            let span = (ems - sms) as f64;
            let clamped = ((ems - now) as f64).clamp(0.0, span);
            Some(((clamped / span) * 1000.0).round() / 10.0)
        }
        _ => None,
    };

    let short_date = ends_at
        .as_deref()
        .map(format_short_month_day)
        .unwrap_or_default();
    let full_date = ends_at.as_deref().map(format_full_date).unwrap_or_default();
    let cycle_word = format_cycle_word(billing_period.as_deref());
    let prefix = if estimated { "~" } else { "" };

    let label: String;
    let mut detail_parts: Vec<String> = Vec::new();

    if status == "past_due" {
        label = "Payment due".to_string();
        detail_parts.push("Subscription payment is overdue".to_string());
        if let Some(ref gpe) = grace_period_end {
            if let Some(gpe_ms) = to_timestamp_ms_str(gpe) {
                let grace_left = gpe_ms - now;
                if grace_left > 0 {
                    detail_parts.push(format!(
                        "Grace period ends in {}",
                        format_duration_ms(grace_left)
                    ));
                }
            }
        }
        if action_url.is_some() {
            detail_parts.push("Click Pay to resolve billing".to_string());
        }
    } else if status == "expired" {
        label = if !short_date.is_empty() {
            format!("Ended {}", short_date)
        } else {
            "Subscription ended".to_string()
        };
        detail_parts.push(if !full_date.is_empty() {
            format!("Subscription ended on {}", full_date)
        } else {
            "Subscription has ended".to_string()
        });
    } else if status == "trialing" {
        label = if !short_date.is_empty() {
            format!("Trial {}", short_date)
        } else {
            "Trial active".to_string()
        };
        if !full_date.is_empty() {
            detail_parts.push(format!("Trial ends {}", full_date));
        }
    } else if status == "canceling" || will_renew == Some(false) {
        label = if !short_date.is_empty() {
            format!("Ends {}", short_date)
        } else {
            "Canceled".to_string()
        };
        if !full_date.is_empty() {
            detail_parts.push(format!(
                "Canceled · access ends {} (won't renew)",
                full_date
            ));
        }
    } else if will_renew == Some(true) {
        label = if !short_date.is_empty() {
            format!("{}Renews {}", prefix, short_date)
        } else {
            "Auto-renews".to_string()
        };
        if !full_date.is_empty() {
            detail_parts.push(if estimated {
                format!("Est. auto-renewal {} (active card)", full_date)
            } else {
                format!("Renews {}", full_date)
            });
        }
    } else {
        label = if !short_date.is_empty() {
            format!("{}Period {}", prefix, short_date)
        } else {
            "Billing period".to_string()
        };
        if !full_date.is_empty() {
            detail_parts.push(format!("Current period ends {}", full_date));
        }
    }

    if status != "past_due" && status != "expired" {
        if let Some(rem) = remaining_ms {
            if rem > 0 {
                detail_parts.push(format!("{} left", format_duration_ms(rem)));
            }
        }
    }
    if !cycle_word.is_empty() {
        detail_parts.push(cycle_word.to_string());
    }
    if status != "past_due" && status != "expired" {
        if let Some(pct) = period_pct_remaining {
            detail_parts.push(format!("{}% of cycle left", pct.round() as i64));
        }
    }
    if let Some(note) = raw.get_str("detailNote").filter(|s| !s.is_empty()) {
        detail_parts.push(note.to_string());
    }
    if source == "manual" {
        detail_parts.push("Manual date".to_string());
    } else if estimated {
        detail_parts.push("Override in Settings if annual".to_string());
    }

    Some(json_obj! {
        "status" => status,
        "endsAt" => ends_at,
        "periodStart" => period_start,
        "gracePeriodEnd" => grace_period_end,
        "billingPeriod" => billing_period,
        "willRenew" => will_renew,
        "estimated" => estimated,
        "source" => source,
        "urgency" => urgency,
        "remainingMs" => remaining_ms,
        "periodPctRemaining" => period_pct_remaining,
        "actionUrl" => action_url,
        "label" => label,
        "detail" => detail_parts.join(" · "),
    })
}

/// Merge API-detected subscription info with optional per-provider manual
/// overrides from config.json.
///
/// Precedence:
/// 1. API `past_due` always wins (so overdue invoices are never masked).
/// 2. Manual user-configured due date overrides active/estimated API dates (or
///    fills in providers whose API does not expose billing dates).
/// 3. API-detected subscription cycle / renewal / expiration date.
pub fn resolve_provider_subscription(
    provider_id: &str,
    api_sub: Option<&Json>,
    manual_cfg: Option<&Json>,
    now: i64,
) -> Option<Json> {
    if let Some(api) = api_sub {
        if api.is_object() && api.get_str("status") == Some("past_due") {
            return finalize_subscription(api, Some(provider_id), now);
        }
    }

    if let Some(cfg) = manual_cfg {
        if let Some(mut manual_win) = resolve_manual_date_window(cfg, now) {
            let action_url = api_sub
                .and_then(|a| a.get_str("actionUrl"))
                .filter(|s| !s.is_empty())
                .or_else(|| default_billing_url(provider_id));
            manual_win.set("actionUrl", Json::from(action_url));
            return finalize_subscription(&manual_win, Some(provider_id), now);
        }
    }

    if let Some(api) = api_sub {
        if api.is_object() {
            return finalize_subscription(api, Some(provider_id), now);
        }
    }

    None
}

pub fn annotate_provider_subscriptions(providers: &mut [Json], cfg: &Json, now: i64) {
    let mut count_by_type: HashMap<String, usize> = HashMap::new();
    for prov in providers.iter() {
        if !prov.is_object() {
            continue;
        }
        let t = prov
            .get_str("providerType")
            .filter(|s| !s.is_empty())
            .or_else(|| prov.get_str("id").filter(|s| !s.is_empty()));
        if let Some(t) = t {
            *count_by_type.entry(t.to_string()).or_insert(0) += 1;
        }
    }

    for prov in providers.iter_mut() {
        if !prov.is_object() {
            continue;
        }
        let Some(prov_id) = prov
            .get_str("id")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let base_id = prov
            .get_str("providerType")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| prov_id.clone());
        let acct_sub_key = prov
            .get_str("accountKey")
            .filter(|s| !s.is_empty())
            .map(|ak| format!("{}:{}", base_id, ak));
        let has_multiple = count_by_type.get(&base_id).copied().unwrap_or(0) > 1;

        // Never bleed a provider-level manual date onto other accounts when a provider has multiple accounts
        let provider_manual = if !has_multiple || prov_id == base_id {
            cfg.get("providers")
                .and_then(|p| p.get(&base_id))
                .and_then(|p| p.get("subscription"))
                .filter(|v| v.is_object())
        } else {
            None
        };
        let acct_manual = acct_sub_key
            .as_deref()
            .and_then(|k| cfg.get("accountSubscriptions").and_then(|m| m.get(k)))
            .filter(|v| v.is_object());
        let manual_cfg = acct_manual.or(provider_manual);

        let is_free = prov
            .get_str("plan")
            .map(|p| p.eq_ignore_ascii_case("free"))
            .unwrap_or(false);
        let api_sub = prov
            .get("subscription")
            .filter(|v| v.is_object())
            .cloned();
        let resolved = if is_free {
            api_sub
                .as_ref()
                .filter(|a| a.get_str("status") == Some("past_due"))
                .and_then(|a| finalize_subscription(a, Some(&base_id), now))
        } else {
            resolve_provider_subscription(&base_id, api_sub.as_ref(), manual_cfg, now)
        };
        prov.set("subscription", Json::from(resolved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_billing_urls_and_period_inference() {
        assert_eq!(
            default_billing_url("claude"),
            Some("https://claude.ai/settings/billing")
        );
        assert_eq!(
            default_billing_url("antigravity"),
            Some("https://one.google.com/settings")
        );
        assert_eq!(
            default_billing_url("codex"),
            Some("https://chatgpt.com/#settings/Subscription")
        );
        assert_eq!(
            default_billing_url("copilot"),
            Some("https://github.com/settings/billing")
        );
        assert_eq!(
            default_billing_url("cursor"),
            Some("https://www.cursor.com/settings")
        );
        assert_eq!(default_billing_url("unknown"), None);

        assert_eq!(
            infer_billing_period_from_span(
                Some("2026-12-04T18:47:27Z"),
                Some("2026-12-11T18:47:27Z")
            ),
            Some("weekly")
        );
        assert_eq!(
            infer_billing_period_from_span(
                Some("2026-11-15T00:00:00Z"),
                Some("2026-12-15T00:00:00Z")
            ),
            Some("monthly")
        );
        assert_eq!(
            infer_billing_period_from_span(
                Some("2026-01-01T00:00:00Z"),
                Some("2027-01-01T00:00:00Z")
            ),
            Some("yearly")
        );
        assert_eq!(
            infer_billing_period_from_span(
                Some("2026-12-11T00:00:00Z"),
                Some("2026-12-04T00:00:00Z")
            ),
            None
        );
    }

    #[test]
    fn monthly_anniversary_clamps_month_end_like_stripe() {
        let now = parse_date_ms("2026-02-15T00:00:00Z").unwrap();
        let (start, end) =
            compute_monthly_anniversary_window("2026-01-31T10:00:00Z", now).unwrap();
        assert_eq!(start, "2026-01-31T10:00:00.000Z");
        assert_eq!(end, "2026-02-28T10:00:00.000Z");

        let now_mar = parse_date_ms("2026-03-10T00:00:00Z").unwrap();
        let (start2, end2) =
            compute_monthly_anniversary_window("2026-01-31T10:00:00Z", now_mar).unwrap();
        assert_eq!(start2, "2026-02-28T10:00:00.000Z");
        assert_eq!(end2, "2026-03-31T10:00:00.000Z");
    }

    #[test]
    fn finalize_handles_past_due_canceling_estimated_and_soon_urgency() {
        let now = parse_date_ms("2026-12-09T22:00:00Z").unwrap();

        // Past due with hosted invoice URL and grace period
        let past_due_raw = json_obj! {
            "status" => "past_due",
            "gracePeriodEnd" => "2026-12-12T00:00:00Z",
            "actionUrl" => "https://claude.ai/settings/billing/inv-123?action=pay_overdue_invoice",
        };
        let fin_pd = finalize_subscription(&past_due_raw, Some("claude"), now).unwrap();
        assert_eq!(fin_pd.get_str("status"), Some("past_due"));
        assert_eq!(fin_pd.get_str("urgency"), Some("overdue"));
        assert_eq!(fin_pd.get_str("label"), Some("Payment due"));
        assert_eq!(
            fin_pd.get_str("actionUrl"),
            Some("https://claude.ai/settings/billing/inv-123?action=pay_overdue_invoice")
        );
        assert!(fin_pd
            .get_str("detail")
            .unwrap()
            .contains("Grace period ends in"));

        // Non-HTTPS actionUrl falls back to default billing URL
        let bad_url_raw = json_obj! {
            "status" => "active",
            "endsAt" => "2026-12-23T22:51:23Z",
            "willRenew" => false,
            "actionUrl" => "http://insecure.example/pay",
        };
        let fin_cancel = finalize_subscription(&bad_url_raw, Some("codex"), now).unwrap();
        assert_eq!(fin_cancel.get_str("label"), Some("Ends Dec 23"));
        assert_eq!(
            fin_cancel.get_str("actionUrl"),
            Some("https://chatgpt.com/#settings/Subscription")
        );

        // Weekly soon urgency
        let soon_raw = json_obj! {
            "status" => "active",
            "periodStart" => "2026-12-04T18:47:27Z",
            "endsAt" => "2026-12-11T18:47:27Z",
        };
        let fin_soon = finalize_subscription(&soon_raw, Some("cursor"), now).unwrap();
        assert_eq!(fin_soon.get_str("urgency"), Some("soon"));
        assert_eq!(fin_soon.get_str("billingPeriod"), Some("weekly"));
        assert_eq!(fin_soon.get_str("label"), Some("Period Dec 11"));

        // Estimated active renewal
        let est_raw = json_obj! {
            "status" => "active",
            "periodStart" => "2026-11-15T12:00:00Z",
            "endsAt" => "2026-12-15T12:00:00Z",
            "willRenew" => true,
            "estimated" => true,
        };
        let fin_est = finalize_subscription(&est_raw, Some("claude"), now).unwrap();
        assert_eq!(fin_est.get_str("label"), Some("~Renews Dec 15"));
        assert!(fin_est
            .get_str("detail")
            .unwrap()
            .contains("Override in Settings if annual"));
    }

    #[test]
    fn purchase_date_with_renewal_off_keeps_the_full_paid_month() {
        let cfg = json_obj! {
            "purchaseDate" => "2026-12-13",
            "cycle" => "monthly",
            "autoRenew" => false,
        };
        for at in ["2026-12-13T23:55:00Z", "2026-12-14T12:00:00Z"] {
            let now = parse_date_ms(at).unwrap();
            let sub = resolve_provider_subscription("antigravity", None, Some(&cfg), now).unwrap();
            assert_eq!(sub.get_str("label"), Some("Ends Jan 13"));
            assert_eq!(sub.get_str("endsAt"), Some("2027-01-13T23:59:59.000Z"));
            assert_eq!(sub.get_bool("willRenew"), Some(false));
        }
        let after = parse_date_ms("2027-01-15T12:00:00Z").unwrap();
        let sub = resolve_manual_date_window(&cfg, after).unwrap();
        assert_eq!(sub.get_str("status"), Some("expired"));
    }

    #[test]
    fn manual_dates_and_precedence_and_multi_account_isolation() {
        let now = parse_date_ms("2026-12-09T12:00:00Z").unwrap();

        // Auto-advancing monthly manual due date
        let manual_auto = resolve_manual_date_window(
            &json_obj! { "dueDate" => "2026-11-15", "cycle" => "monthly", "autoRenew" => true },
            now,
        )
        .unwrap();
        assert_eq!(manual_auto.get_str("status"), Some("active"));
        assert_eq!(manual_auto.get_str("endsAt"), Some("2026-12-15T23:59:59.000Z"));

        // Expired one-time manual date
        let manual_once = resolve_manual_date_window(
            &json_obj! { "dueDate" => "2026-12-01", "cycle" => "once", "autoRenew" => false },
            now,
        )
        .unwrap();
        assert_eq!(manual_once.get_str("status"), Some("expired"));
        assert!(manual_once.get("periodStart").unwrap().is_null());

        // Invalid date (2026 is not a leap year) -> None
        assert_eq!(
            resolve_manual_date_window(&json_obj! { "purchaseDate" => "2026-02-29" }, now),
            None
        );

        // Purchase date covers full cycle & preserves anchor day across shorter months
        let jan31 = json_obj! { "purchaseDate" => "2027-01-31", "cycle" => "monthly", "autoRenew" => true };
        let mid_feb = parse_date_ms("2027-02-15T12:00:00Z").unwrap();
        assert_eq!(
            &resolve_manual_date_window(&jan31, mid_feb)
                .unwrap()
                .get_str("endsAt")
                .unwrap()[..10],
            "2027-02-28"
        );
        let mid_mar = parse_date_ms("2027-03-15T12:00:00Z").unwrap();
        assert_eq!(
            &resolve_manual_date_window(&jan31, mid_mar)
                .unwrap()
                .get_str("endsAt")
                .unwrap()[..10],
            "2027-03-31"
        );

        // Precedence: API past_due beats manual; manual beats active API
        let api_past_due = json_obj! { "status" => "past_due", "endsAt" => "2026-12-05T00:00:00Z" };
        let manual_cfg = json_obj! { "dueDate" => "2027-01-15", "cycle" => "monthly", "autoRenew" => true };
        let kept = resolve_provider_subscription("claude", Some(&api_past_due), Some(&manual_cfg), now).unwrap();
        assert_eq!(kept.get_str("status"), Some("past_due"));

        let api_active = json_obj! { "status" => "active", "endsAt" => "2026-12-15T12:00:00Z", "willRenew" => true, "estimated" => true };
        let manual_yearly = json_obj! { "dueDate" => "2027-11-09", "cycle" => "yearly", "autoRenew" => true };
        let overridden = resolve_provider_subscription("claude", Some(&api_active), Some(&manual_yearly), now).unwrap();
        assert_eq!(overridden.get_str("source"), Some("manual"));
        assert_eq!(overridden.get_str("billingPeriod"), Some("yearly"));
        assert_eq!(overridden.get_bool("estimated"), Some(false));

        // Multi-account isolation in annotate_provider_subscriptions
        let cfg = json_obj! {
            "providers" => json_obj! {
                "codex" => json_obj! {
                    "subscription" => json_obj! { "dueDate" => "2026-12-20", "cycle" => "monthly", "autoRenew" => true }
                }
            },
            "accountSubscriptions" => json_obj! {
                "codex:acct-2" => json_obj! { "dueDate" => "2026-12-28", "cycle" => "monthly", "autoRenew" => false }
            }
        };
        let mut cards = vec![
            json_obj! { "id" => "codex", "providerType" => "codex", "accountKey" => "acct-1", "subscription" => Json::Null },
            json_obj! { "id" => "codex:1234", "providerType" => "codex", "accountKey" => "acct-2", "subscription" => Json::Null },
            json_obj! { "id" => "codex:5678", "providerType" => "codex", "accountKey" => "acct-3", "subscription" => Json::Null },
        ];
        annotate_provider_subscriptions(&mut cards, &cfg, now);
        assert_eq!(cards[0].get("subscription").unwrap().get_str("label"), Some("Renews Dec 20"));
        assert_eq!(cards[1].get("subscription").unwrap().get_str("label"), Some("Ends Dec 28"));
        assert!(cards[2].get("subscription").unwrap().is_null());

        // Free accounts must not display stale manual renewal badges (only API past_due)
        let free_cfg = json_obj! {
            "accountSubscriptions" => json_obj! {
                "antigravity:free@example.com" => json_obj! { "purchaseDate" => "2026-12-09", "cycle" => "monthly", "autoRenew" => true }
            }
        };
        let mut free_cards = vec![
            json_obj! { "id" => "antigravity:1111", "providerType" => "antigravity", "accountKey" => "free@example.com", "plan" => "Free", "subscription" => Json::Null },
        ];
        annotate_provider_subscriptions(&mut free_cards, &free_cfg, now);
        assert!(free_cards[0].get("subscription").unwrap().is_null());
    }
}
