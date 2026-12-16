//! Quota low-threshold alert deduplication.
//!
//! Keep account identifiers in memory only — Windows may show alerts on the lock screen.

use std::collections::HashSet;

use crate::json::Json;

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) | Some(Json::Bool(false)) => false,
        Some(Json::Bool(true)) => true,
        Some(Json::Num(n)) => n.is_finite() && *n != 0.0,
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

fn first_truthy(primary: Option<&Json>, fallback: Option<&Json>) -> Json {
    if is_truthy(primary) {
        primary.cloned().unwrap_or(Json::Null)
    } else {
        fallback.cloned().unwrap_or(Json::Null)
    }
}

#[derive(Debug, Default)]
pub struct QuotaAlerts {
    low: HashSet<String>,
    threshold: i64,
}

impl QuotaAlerts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn collect(&mut self, providers: &[Json], threshold: i64) -> Option<String> {
        if self.threshold != threshold {
            self.threshold = threshold;
            self.low.clear();
        }
        if !matches!(threshold, 10 | 20 | 30) {
            return None;
        }

        let threshold_f = threshold as f64;
        let mut count: usize = 0;
        let mut lowest = f64::INFINITY;
        let mut window = String::new();

        for provider in providers {
            if provider.get_str("status") != Some("live") || provider.get_bool("enabled") == Some(false) {
                continue;
            }
            let Some(sections) = provider.get("sections").and_then(Json::as_array) else {
                continue;
            };
            let prov_type = first_truthy(provider.get("providerType"), provider.get("id"));
            let acct_key = first_truthy(provider.get("accountKey"), provider.get("id"));

            for section in sections {
                let Some(buckets) = section.get("buckets").and_then(Json::as_array) else {
                    continue;
                };
                let sec_id = section.get("id").cloned().unwrap_or(Json::Null);

                for bucket in buckets {
                    let Some(pct) = bucket.get("remainingPct").and_then(Json::as_f64) else {
                        continue;
                    };
                    if is_truthy(bucket.get("unlimited"))
                        || is_truthy(bucket.get("pendingSync"))
                        || is_truthy(bucket.get("blockedBy"))
                        || !pct.is_finite()
                        || !(0.0..=100.0).contains(&pct)
                    {
                        continue;
                    }

                    let bucket_id = bucket.get("id").cloned().unwrap_or(Json::Null);
                    let key = Json::Arr(vec![
                        prov_type.clone(),
                        acct_key.clone(),
                        sec_id.clone(),
                        bucket_id,
                    ])
                    .to_string_compact();

                    if pct > threshold_f {
                        self.low.remove(&key);
                    } else if !self.low.contains(&key) {
                        self.low.insert(key);
                        count += 1;
                        if pct < lowest {
                            lowest = pct;
                            window = match bucket.get_i64("windowSeconds") {
                                Some(604800) => "Weekly".into(),
                                Some(86400) => "Daily".into(),
                                Some(n) if n > 0 && n % 3600 == 0 => format!("{}h", n / 3600),
                                _ => String::new(),
                            };
                        }
                    }
                }
            }
        }

        if count == 0 {
            return None;
        }

        let remaining = if lowest > 0.0 && lowest < 1.0 {
            "<1%".to_string()
        } else {
            format!("{}%", (lowest * 10.0).round() / 10.0)
        };

        Some(if count > 1 {
            format!("{count} quotas · {remaining} lowest")
        } else if window.is_empty() {
            format!("{remaining} left")
        } else {
            format!("{remaining} left · {window}")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_obj;

    fn reading(remaining_pct: Json, overrides: &[(&str, Json)], account_key: &str) -> Json {
        let mut bucket = json_obj! {
            "id" => "weekly",
            "windowSeconds" => 604800,
            "remainingPct" => remaining_pct,
        };
        for (k, v) in overrides {
            bucket.set(*k, v.clone());
        }
        let section = json_obj! {
            "id" => "main",
            "buckets" => vec![bucket],
        };
        json_obj! {
            "providerType" => "codex",
            "status" => "live",
            "accountKey" => account_key,
            "sections" => vec![section],
        }
    }

    #[test]
    fn one_alert_per_low_period_across_gaps_and_cached_readings() {
        let mut alerts = QuotaAlerts::new();
        assert_eq!(alerts.collect(&[reading(Json::from(12), &[], "a@example.org")], 0), None);

        let msg1 = alerts
            .collect(&[reading(Json::from(20), &[], "a@example.org")], 20)
            .expect("should alert at threshold");
        assert!(msg1.contains("20% left"), "got: {}", msg1);
        assert_eq!(msg1, "20% left · Weekly");

        // Gaps and cached readings must not clear the deduplication state
        assert_eq!(alerts.collect(&[], 20), None);
        let mut cached = reading(Json::from(80), &[], "a@example.org");
        cached.set("status", Json::from("cached"));
        assert_eq!(alerts.collect(&[cached], 20), None);
        assert_eq!(alerts.collect(&[reading(Json::from(1), &[], "a@example.org")], 20), None);

        // Recovering above threshold clears state
        assert_eq!(alerts.collect(&[reading(Json::from(21), &[], "a@example.org")], 20), None);

        // Dropping below threshold again alerts with fractional < 1% wording
        let msg2 = alerts
            .collect(&[reading(Json::from(0.1), &[], "a@example.org")], 20)
            .expect("should alert again after recovery");
        assert!(msg2.contains("<1%"), "got: {}", msg2);
    }

    #[test]
    fn ignores_unavailable_unlimited_gated_and_invalid_readings() {
        let mut alerts = QuotaAlerts::new();
        for status in ["cached", "rate_limited", "error"] {
            let mut r = reading(Json::from(1), &[], "a@example.org");
            r.set("status", Json::from(status));
            assert_eq!(alerts.collect(&[r], 10), None);
        }

        let cases: Vec<(&str, Json)> = vec![
            ("pendingSync", Json::Bool(true)),
            ("blockedBy", Json::from("weekly")),
            ("unlimited", Json::Bool(true)),
            ("remainingPct", Json::Null),
            ("remainingPct", Json::from(-1)),
            ("remainingPct", Json::from(101)),
            ("remainingPct", Json::Num(f64::NAN)),
        ];
        for (k, v) in cases {
            assert_eq!(
                alerts.collect(&[reading(Json::from(0), &[(k, v)], "a@example.org")], 10),
                None
            );
        }

        let zero_msg = alerts
            .collect(&[reading(Json::from(0), &[], "a@example.org")], 10)
            .expect("0% should alert");
        assert!(zero_msg.contains("0% left"), "got: {}", zero_msg);
    }

    #[test]
    fn aggregate_notification_counts_accounts_separately_without_leaking_identity() {
        let mut alerts = QuotaAlerts::new();
        let msg = alerts
            .collect(
                &[
                    reading(Json::from(8), &[], "private@example.org"),
                    reading(Json::from(2), &[], "second@example.org"),
                ],
                10,
            )
            .expect("should emit aggregate alert");
        assert!(msg.contains("2 quotas"), "got: {}", msg);
        assert!(msg.contains("2%"), "got: {}", msg);
        for forbidden in ["example", "private", "second", "codex"] {
            assert!(!msg.contains(forbidden), "leaked '{}' in '{}'", forbidden, msg);
        }
    }

    #[test]
    fn threshold_change_rearms_and_hidden_providers_cannot_alert() {
        let mut alerts = QuotaAlerts::new();
        let mut sample = reading(Json::from(5), &[], "synthetic");
        sample.set("enabled", Json::Bool(false));
        assert_eq!(alerts.collect(&[sample.clone()], 10), None);
        sample.set("enabled", Json::Bool(true));
        assert_eq!(alerts.collect(&[sample.clone()], 15), None);
        assert!(alerts.collect(&[sample.clone()], 10).is_some());
        assert!(alerts.collect(&[sample], 20).is_some());
    }

    #[test]
    fn disabling_threshold_clears_low_state() {
        let mut alerts = QuotaAlerts::new();
        assert!(alerts.collect(&[reading(Json::from(5), &[], "u1")], 10).is_some());
        assert_eq!(alerts.collect(&[reading(Json::from(5), &[], "u1")], 0), None);
        // Re-enabling should fire again since disabling cleared state
        assert!(alerts.collect(&[reading(Json::from(5), &[], "u1")], 10).is_some());
    }
}
