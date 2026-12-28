//! Perfect Rate Calculator & Local Burn-Rate Tracker.
//!
//! Computes ideal pacing markers ("Perfect Rate") and window divisions for timed
//! quota windows (3h, 5h, Weekly 7-part, Monthly 4-part, and custom windows),
//! plus observed consumption-rate depletion estimates for untimed or custom-limit
//! bars using lightweight local-only polling history.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::json::Json;
use crate::json_obj;
use crate::time::{format_iso_utc, parse_date_ms};
use crate::utils::{read_json_safe, write_json_compact_fast};

const MAX_SAMPLES_PER_BUCKET: usize = 64;
const MAX_SAMPLE_AGE_MS: i64 = 14 * 24 * 3600 * 1000;
const MIN_RECORD_INTERVAL_MS: i64 = 60 * 1000;
const IDLE_FLUSH_INTERVAL_MS: i64 = 15 * 60 * 1000;
const PRUNE_KEYS_INTERVAL_MS: i64 = 60 * 60 * 1000;
const MIN_RATE_SPAN_MS: i64 = 60 * 1000;
const MIN_RATE_DROP_PCT: f64 = 0.2;
const REFILL_JUMP_PCT: f64 = 5.0;

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) | Some(Json::Bool(false)) => false,
        Some(Json::Bool(true)) => true,
        Some(Json::Num(n)) => n.is_finite() && *n != 0.0,
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

fn json_to_f64(val: &Json) -> Option<f64> {
    match val {
        Json::Num(n) if n.is_finite() => Some(*n),
        Json::Str(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

/// JavaScript `Math.round` semantics (half toward +infinity, normalizing -0.0 to 0.0).
fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let r = if x < 0.0 && (x - x.floor()) == 0.5 {
        x.ceil()
    } else {
        x.round()
    };
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round1(n: f64) -> f64 {
    let r = js_round(n * 10.0) / 10.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round2(n: f64) -> f64 {
    let r = js_round(n * 100.0) / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn format_compact_pct(val: f64) -> String {
    if !val.is_finite() {
        return "--".to_string();
    }
    let r = round1(val);
    if r.fract() == 0.0 {
        format!("{}", r as i64)
    } else {
        format!("{:.1}", r)
    }
}

fn format_duration_hours(hours: f64) -> String {
    if !hours.is_finite() || hours < 0.0 {
        return String::new();
    }
    let total_min = js_round(hours * 60.0) as i64;
    if total_min < 1 {
        return "<1m".to_string();
    }
    if total_min < 60 {
        return format!("{}m", total_min);
    }
    let total_hours = total_min / 60;
    let mins = total_min % 60;
    if total_hours < 24 {
        return if mins > 0 {
            format!("{}h {}m", total_hours, mins)
        } else {
            format!("{}h", total_hours)
        };
    }
    let days = total_hours / 24;
    let rem_hours = total_hours % 24;
    if days > 60 {
        return ">60d".to_string();
    }
    if rem_hours > 0 {
        format!("{}d {}h", days, rem_hours)
    } else {
        format!("{}d", days)
    }
}

fn format_rate_num(v: f64) -> String {
    if v >= 10.0 {
        format!("{}", js_round(v) as i64)
    } else {
        let r = round1(v);
        if r.fract() == 0.0 {
            format!("{}", r as i64)
        } else {
            format!("{:.1}", r)
        }
    }
}

fn format_burn_rate(pct_per_hour: f64, window_seconds: f64) -> String {
    if !pct_per_hour.is_finite() || pct_per_hour <= 0.0 {
        return String::new();
    }
    if window_seconds >= 5.0 * 86_400.0 || pct_per_hour < 0.8 {
        let per_day = pct_per_hour * 24.0;
        format!("{}%/d", format_rate_num(per_day))
    } else {
        format!("{}%/h", format_rate_num(pct_per_hour))
    }
}

/// Determine clean equal-part division count for a quota window:
/// - Weekly (7d) -> 7 parts (1 day per part)
/// - 5h Window -> 5 parts (1 hour per part)
/// - 3h Window -> 3 parts (1 hour per part)
/// - Monthly (~30d) -> 4 parts (~1 week per part)
/// - Custom windows -> clean integer count matching hours/days/weeks
pub fn compute_divisions(window_seconds: f64) -> Option<i64> {
    if !window_seconds.is_finite() || window_seconds <= 0.0 {
        return None;
    }
    let hours = window_seconds / 3600.0;
    let days = window_seconds / 86_400.0;

    if hours <= 1.2 {
        return Some(4);
    }
    if hours <= 8.5 {
        return Some((js_round(hours) as i64).clamp(2, 8));
    }
    if hours <= 36.0 {
        return Some(4);
    }
    if days <= 10.5 {
        return Some((js_round(days) as i64).clamp(2, 10));
    }
    if days <= 21.0 {
        return Some((js_round(days / 7.0) as i64).max(2));
    }
    Some(4)
}

struct ObservedBurn {
    burn_pct_per_hour: f64,
}

fn compute_observed_burn(
    samples: &[(i64, f64)],
    current_rem: f64,
    now: i64,
) -> Option<ObservedBurn> {
    if samples.is_empty() {
        return None;
    }

    // Walk backward to find the earliest sample in the current unbroken depletion cycle
    let mut earliest: Option<(i64, f64)> = None;
    let mut prev_rem = current_rem;

    for &(t, rem) in samples.iter().rev() {
        if !rem.is_finite() {
            continue;
        }
        if t >= now {
            continue;
        }
        // If quota refilled between sample and prev_rem, stop before the refill
        if prev_rem > rem + REFILL_JUMP_PCT {
            break;
        }
        earliest = Some((t, rem));
        prev_rem = rem;
    }

    let (earliest_t, earliest_rem) = earliest?;
    let dt_ms = now - earliest_t;
    let drop = earliest_rem - current_rem;
    if dt_ms < MIN_RATE_SPAN_MS || drop < MIN_RATE_DROP_PCT {
        return None;
    }

    Some(ObservedBurn {
        burn_pct_per_hour: drop / (dt_ms as f64 / 3_600_000.0),
    })
}

fn parse_reset_ms(val: Option<&Json>) -> Option<i64> {
    match val {
        Some(Json::Str(s)) => parse_date_ms(s),
        Some(Json::Num(n)) if n.is_finite() => Some(n.trunc() as i64),
        _ => None,
    }
}

pub fn compute_perfect_rate(bucket: &Json, samples: &[(i64, f64)], now: i64) -> Option<Json> {
    if !bucket.is_object() {
        return None;
    }
    if is_truthy(bucket.get("unlimited")) || is_truthy(bucket.get("pendingSync")) {
        return None;
    }
    let rem_raw = bucket.get("remainingPct").and_then(json_to_f64)?;
    let remaining_pct = rem_raw.clamp(0.0, 100.0);
    if !remaining_pct.is_finite() {
        return None;
    }

    let used_pct = bucket
        .get("usedPct")
        .and_then(json_to_f64)
        .map(|u| u.clamp(0.0, 100.0))
        .unwrap_or_else(|| round1(100.0 - remaining_pct));

    let window_seconds = bucket
        .get_f64("windowSeconds")
        .filter(|&w| w.is_finite() && w > 0.0);
    let reset_ms = parse_reset_ms(bucket.get("resetAt"));
    let has_valid_reset = reset_ms.is_some();

    if let (Some(win_sec), Some(r_ms)) = (window_seconds, reset_ms) {
        let window_ms = win_sec * 1000.0;
        let time_remaining_ms = ((r_ms - now) as f64).clamp(0.0, window_ms);
        let time_elapsed_ms = (window_ms - time_remaining_ms).max(0.0);
        let ideal_remaining_pct = round1((time_remaining_ms / window_ms) * 100.0);
        let ideal_used_pct = round1(100.0 - ideal_remaining_pct);
        let delta_pct = round1(remaining_pct - ideal_remaining_pct);
        let divisions = compute_divisions(win_sec);
        let ideal_burn_pct_per_hour = 100.0 / (win_sec / 3600.0);

        let window_burn_pct_per_hour =
            if used_pct > 0.0 && time_elapsed_ms >= MIN_RATE_SPAN_MS as f64 {
                Some(used_pct / (time_elapsed_ms / 3_600_000.0))
            } else {
                None
            };
        let observed = compute_observed_burn(samples, remaining_pct, now);
        let burn_pct_per_hour = window_burn_pct_per_hour
            .filter(|&b| b > 0.0)
            .or_else(|| observed.map(|o| o.burn_pct_per_hour).filter(|&b| b > 0.0));

        let pace_ratio = if ideal_used_pct >= 0.5 && used_pct > 0.0 {
            round2(used_pct / ideal_used_pct)
        } else if let Some(burn) = burn_pct_per_hour {
            if ideal_burn_pct_per_hour > 0.0 {
                round2(burn / ideal_burn_pct_per_hour)
            } else {
                0.0
            }
        } else {
            0.0
        };

        let mut est_hours_to_empty: Option<f64> = None;
        let mut est_empty_at: Option<String> = None;
        let mut projected_remaining_at_reset = remaining_pct;
        let mut exhausts_before_reset = false;

        if remaining_pct <= 0.0 {
            est_hours_to_empty = Some(0.0);
            projected_remaining_at_reset = 0.0;
        } else if let Some(burn) = burn_pct_per_hour {
            let est_h = round2(remaining_pct / burn);
            est_hours_to_empty = Some(est_h);
            let est_empty_ms = now as f64 + est_h * 3_600_000.0;
            if est_empty_ms.is_finite() {
                est_empty_at = Some(format_iso_utc(est_empty_ms.trunc() as i64));
            }
            projected_remaining_at_reset =
                round1((remaining_pct - burn * (time_remaining_ms / 3_600_000.0)).max(0.0));
            exhausts_before_reset = est_empty_ms < (r_ms as f64 - 60_000.0);
        }

        let pace_status = if remaining_pct <= 0.0 {
            "exhausted"
        } else if exhausts_before_reset && (delta_pct <= -3.0 || pace_ratio >= 1.12) {
            "fast"
        } else if delta_pct >= 5.0 {
            "ahead"
        } else {
            "on_pace"
        };

        let ideal_text = format!("{}% left", format_compact_pct(ideal_remaining_pct));
        let short_note: Option<String>;
        let summary: String;

        if pace_status == "exhausted" {
            short_note = None;
            summary = format!("Perfect rate: {} · Limit reached", ideal_text);
        } else if pace_status == "fast" && est_hours_to_empty.is_some() {
            let est_h = est_hours_to_empty.unwrap();
            let dur = format_duration_hours(est_h);
            let ratio_str = if pace_ratio > 0.0 {
                format!("{:.1}×", pace_ratio)
            } else {
                "fast".to_string()
            };
            let rate_str = burn_pct_per_hour
                .map(|b| format_burn_rate(b, win_sec))
                .unwrap_or_default();
            short_note = Some(format!("~{} at pace ({})", dur, ratio_str));
            summary = format!(
                "Perfect rate: {} · {} pace ({}) · Est. empty in ~{}",
                ideal_text, ratio_str, rate_str, dur
            );
        } else if let Some(burn) = burn_pct_per_hour {
            let tag = if pace_status == "ahead" {
                format!("+{}% headroom", js_round(delta_pct) as i64)
            } else {
                "On pace".to_string()
            };
            let proj_int = js_round(projected_remaining_at_reset) as i64;
            short_note = Some(format!("{} · ~{}% at reset", tag, proj_int));
            summary = format!(
                "Perfect rate: {} · {} ({}) · ~{}% left at reset",
                ideal_text,
                tag,
                format_burn_rate(burn, win_sec),
                proj_int
            );
        } else {
            short_note = if ideal_used_pct >= 3.0 {
                Some(format!("+{}% headroom", js_round(ideal_used_pct) as i64))
            } else {
                None
            };
            summary = format!("Perfect rate: {} · On pace", ideal_text);
        }

        return Some(json_obj! {
            "mode" => "timed",
            "windowSeconds" => win_sec,
            "divisions" => divisions,
            "idealRemainingPct" => ideal_remaining_pct,
            "idealUsedPct" => ideal_used_pct,
            "deltaPct" => delta_pct,
            "paceStatus" => pace_status,
            "paceRatio" => pace_ratio,
            "burnPctPerHour" => burn_pct_per_hour.map(round2),
            "idealBurnPctPerHour" => round2(ideal_burn_pct_per_hour),
            "estHoursToEmpty" => est_hours_to_empty,
            "estEmptyAt" => est_empty_at,
            "projectedRemainingAtReset" => projected_remaining_at_reset,
            "exhaustsBeforeReset" => exhausts_before_reset,
            "shortNote" => short_note,
            "summary" => summary,
            "compactEta" => Json::Null,
        });
    }

    // Untimed or custom limit without known window length
    if remaining_pct <= 0.0 {
        return Some(json_obj! {
            "mode" => "untimed",
            "windowSeconds" => Json::Null,
            "divisions" => Json::Null,
            "idealRemainingPct" => Json::Null,
            "idealUsedPct" => Json::Null,
            "deltaPct" => Json::Null,
            "paceStatus" => "exhausted",
            "paceRatio" => Json::Null,
            "burnPctPerHour" => Json::Null,
            "idealBurnPctPerHour" => Json::Null,
            "estHoursToEmpty" => 0,
            "estEmptyAt" => Json::Null,
            "projectedRemainingAtReset" => Json::Null,
            "exhaustsBeforeReset" => false,
            "shortNote" => "Limit reached",
            "summary" => "Usage limit reached",
            "compactEta" => Json::Null,
        });
    }

    if let Some(obs) = compute_observed_burn(samples, remaining_pct, now) {
        if obs.burn_pct_per_hour > 0.0 {
            let burn = obs.burn_pct_per_hour;
            let est_hours_to_empty = round2(remaining_pct / burn);
            let est_empty_ms = now as f64 + est_hours_to_empty * 3_600_000.0;
            let est_empty_at = if est_empty_ms.is_finite() {
                Some(format_iso_utc(est_empty_ms.trunc() as i64))
            } else {
                None
            };
            let exhausts_before_reset = reset_ms
                .map(|r_ms| est_empty_ms < (r_ms as f64 - 60_000.0))
                .unwrap_or(false);
            let dur = format_duration_hours(est_hours_to_empty);
            let rate_str = format_burn_rate(burn, 0.0);
            let pace_status = if exhausts_before_reset || est_hours_to_empty < 2.0 {
                "fast"
            } else {
                "untimed"
            };
            let compact_eta = if has_valid_reset {
                None
            } else {
                Some(format!("~{}", dur))
            };

            return Some(json_obj! {
                "mode" => "untimed",
                "windowSeconds" => Json::Null,
                "divisions" => Json::Null,
                "idealRemainingPct" => Json::Null,
                "idealUsedPct" => Json::Null,
                "deltaPct" => Json::Null,
                "paceStatus" => pace_status,
                "paceRatio" => Json::Null,
                "burnPctPerHour" => round2(burn),
                "idealBurnPctPerHour" => Json::Null,
                "estHoursToEmpty" => est_hours_to_empty,
                "estEmptyAt" => est_empty_at,
                "projectedRemainingAtReset" => Json::Null,
                "exhaustsBeforeReset" => exhausts_before_reset,
                "shortNote" => format!("Est. ~{} left ({})", dur, rate_str),
                "summary" => format!("Current rate: {} · Est. empty in ~{}", rate_str, dur),
                "compactEta" => compact_eta,
            });
        }
    }

    Some(json_obj! {
        "mode" => "untimed",
        "windowSeconds" => Json::Null,
        "divisions" => Json::Null,
        "idealRemainingPct" => Json::Null,
        "idealUsedPct" => Json::Null,
        "deltaPct" => Json::Null,
        "paceStatus" => "untimed",
        "paceRatio" => Json::Null,
        "burnPctPerHour" => Json::Null,
        "idealBurnPctPerHour" => Json::Null,
        "estHoursToEmpty" => Json::Null,
        "estEmptyAt" => Json::Null,
        "projectedRemainingAtReset" => Json::Null,
        "exhaustsBeforeReset" => false,
        "shortNote" => Json::Null,
        "summary" => "Estimating depletion from live usage",
        "compactEta" => Json::Null,
    })
}

pub struct RateTracker {
    #[allow(dead_code)]
    cache_dir: PathBuf,
    history_path: PathBuf,
    history: Option<HashMap<String, Vec<(i64, f64)>>>,
    pending_save: bool,
    last_saved_ms: i64,
    last_prune_ms: i64,
}

impl RateTracker {
    pub fn new(cache_dir: PathBuf) -> Self {
        let history_path = cache_dir.join("usage_history.json");
        Self {
            cache_dir,
            history_path,
            history: None,
            pending_save: false,
            last_saved_ms: 0,
            last_prune_ms: 0,
        }
    }

    pub fn load(&mut self) {
        if self.history.is_some() {
            return;
        }
        let mut map: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
        if let Some(raw) = read_json_safe(&self.history_path) {
            if let Some(buckets) = raw.get("buckets").and_then(Json::as_object) {
                for (key, val) in buckets {
                    let Some(arr) = val.as_array() else {
                        continue;
                    };
                    let mut samples = Vec::with_capacity(arr.len());
                    for item in arr {
                        let Some(t) = item.get_f64("t") else {
                            continue;
                        };
                        let Some(rem) = item.get_f64("rem") else {
                            continue;
                        };
                        samples.push((t.round() as i64, rem));
                    }
                    map.insert(key.clone(), samples);
                }
            }
        }
        self.history = Some(map);
    }

    pub fn save(&self) -> bool {
        let Some(ref buckets) = self.history else {
            return false;
        };
        let mut keys: Vec<&String> = buckets.keys().collect();
        keys.sort();
        let mut bucket_entries = Vec::with_capacity(keys.len());
        for k in keys {
            let samples = &buckets[k];
            let arr: Vec<Json> = samples
                .iter()
                .map(|&(t, rem)| {
                    json_obj! {
                        "t" => t,
                        "rem" => rem,
                    }
                })
                .collect();
            bucket_entries.push((k.clone(), Json::Arr(arr)));
        }
        let payload = json_obj! {
            "version" => 1,
            "buckets" => Json::Obj(bucket_entries),
        };
        write_json_compact_fast(&self.history_path, &payload)
    }

    pub fn flush_if_pending(&mut self) -> bool {
        if !self.pending_save {
            return true;
        }
        let ok = self.save();
        if ok {
            self.pending_save = false;
            self.last_saved_ms = crate::time::now_ms();
        }
        ok
    }

    fn prune_stale_keys(&mut self, now: i64) -> bool {
        if self.last_prune_ms != 0 && (now - self.last_prune_ms) < PRUNE_KEYS_INTERVAL_MS {
            return false;
        }
        self.last_prune_ms = now;
        let Some(ref mut store) = self.history else {
            return false;
        };
        let cutoff = now - MAX_SAMPLE_AGE_MS;
        let before = store.len();
        store.retain(|_, list| {
            list.retain(|&(t, rem)| rem.is_finite() && t >= cutoff);
            !list.is_empty()
        });
        store.len() != before
    }

    fn record_sample_inner(
        &mut self,
        key: &str,
        remaining_pct: f64,
        now: i64,
    ) -> (Vec<(i64, f64)>, bool) {
        self.load();
        let store = self.history.as_mut().expect("history loaded");
        let cutoff = now - MAX_SAMPLE_AGE_MS;

        let mut pruned: Vec<(i64, f64)> = store
            .get(key)
            .map(|list| {
                list.iter()
                    .copied()
                    .filter(|&(t, rem)| rem.is_finite() && t >= cutoff)
                    .collect()
            })
            .unwrap_or_default();

        let last = pruned.last().copied();

        // If quota refilled (new window started), reset history for this bucket
        if let Some((_, last_rem)) = last {
            if remaining_pct > last_rem + REFILL_JUMP_PCT {
                pruned = vec![(now, remaining_pct)];
                store.insert(key.to_string(), pruned.clone());
                return (pruned, true);
            }
        }

        let changed = last
            .map(|(_, last_rem)| (last_rem - remaining_pct).abs() >= 0.05)
            .unwrap_or(true);
        let enough_time = last
            .map(|(last_t, _)| (now - last_t) >= MIN_RECORD_INTERVAL_MS)
            .unwrap_or(true);

        if last.is_none() || (changed && (now - last.unwrap().0) >= 10_000) || enough_time {
            // Avoid duplicate flat samples back-to-back beyond keeping an anchor & latest point.
            // Do NOT force an immediate disk write on flat/idle timestamp advances!
            if pruned.len() >= 2 && !changed {
                let prev = pruned[pruned.len() - 2];
                let cur_last = pruned[pruned.len() - 1];
                if (prev.1 - cur_last.1).abs() < 0.05 {
                    let idx = pruned.len() - 1;
                    pruned[idx] = (now, remaining_pct);
                    store.insert(key.to_string(), pruned.clone());
                    self.pending_save = true;
                    return (pruned, false);
                }
            }
            pruned.push((now, remaining_pct));
            if pruned.len() > MAX_SAMPLES_PER_BUCKET {
                // Keep earliest anchor sample + most recent samples
                let anchor = pruned[0];
                let tail_start = pruned.len() - (MAX_SAMPLES_PER_BUCKET - 1);
                let mut compacted = Vec::with_capacity(MAX_SAMPLES_PER_BUCKET);
                compacted.push(anchor);
                compacted.extend_from_slice(&pruned[tail_start..]);
                pruned = compacted;
            }
            store.insert(key.to_string(), pruned.clone());
            if last.is_none() || changed {
                return (pruned, true);
            }
            self.pending_save = true;
            return (pruned, false);
        }

        store.insert(key.to_string(), pruned.clone());
        (pruned, false)
    }

    pub fn record_sample(&mut self, key: &str, remaining_pct: f64, now: i64) {
        let _ = self.record_sample_inner(key, remaining_pct, now);
    }

    pub fn annotate_providers(&mut self, providers: &mut [Json], now: i64) {
        let mut dirty = false;

        for prov in providers.iter_mut() {
            if !prov.is_object() {
                continue;
            }
            let cached = prov.get_str("status") == Some("cached");
            let antigravity = prov.get_str("providerType") == Some("antigravity");
            let prov_id = match (prov.get_str("providerType"), prov.get_str("accountKey")) {
                (Some(provider), Some(key)) => crate::utils::make_account_card_id(provider, key, false),
                _ => prov.get_str("id").unwrap_or("").to_string(),
            };
            let should_record = prov.get_str("status") == Some("live");

            let Some(sections) = prov.get_mut("sections").and_then(Json::as_array_mut) else {
                continue;
            };

            for sec in sections.iter_mut() {
                if !sec.is_object() {
                    continue;
                }
                let Some(buckets) = sec.get_mut("buckets").and_then(Json::as_array_mut) else {
                    continue;
                };

                for bucket in buckets.iter_mut() {
                    if !bucket.is_object() || is_truthy(bucket.get("unlimited")) {
                        continue;
                    }
                    let pending_sync = is_truthy(bucket.get("pendingSync"));
                    let Some(rem_pct) = bucket.get("remainingPct").and_then(json_to_f64) else {
                        continue;
                    };
                    let bucket_id = bucket.get_str("id").unwrap_or("").to_string();
                    let key = format!("{}:{}", prov_id, bucket_id);

                    let samples = if should_record && !pending_sync {
                        let (s, is_dirty) = self.record_sample_inner(&key, rem_pct, now);
                        if is_dirty {
                            dirty = true;
                        }
                        s
                    } else {
                        self.load();
                        self.history
                            .as_ref()
                            .and_then(|h| h.get(&key))
                            .cloned()
                            .unwrap_or_default()
                    };

                    let weekly = antigravity && bucket_id.contains("weekly");
                    let threshold = if weekly { 1.0 } else { 0.5 };
                    if rem_pct < threshold || bucket.get_bool("weeklyPaused") == Some(true) {
                        if let (Some(end), Some(seconds)) = (
                            parse_reset_ms(bucket.get("resetAt")), bucket.get_i64("windowSeconds")
                        ) {
                            let start = end.saturating_sub(seconds.saturating_mul(1000));
                            // A depleted Gemini week can fluctuate back above 1%.
                            let recovery = if weekly { 2.0 } else { threshold };
                            let first = samples.iter().rev()
                                .take_while(|&&(t, rem)| t >= start && t <= now && rem < recovery)
                                .filter(|&&(_, rem)| rem < threshold)
                                .last();
                            if let Some(&(at, _)) = first {
                                bucket.set("exhaustedAt", Json::from(at));
                            }
                        }
                    }
                    if cached || pending_sync { continue; }
                    let rate = compute_perfect_rate(bucket, &samples, now);
                    bucket.set("rate", Json::from(rate));
                }
            }
        }

        if self.prune_stale_keys(now) {
            self.pending_save = true;
        }

        let flush_idle = self.pending_save
            && (self.last_saved_ms == 0 || (now - self.last_saved_ms) >= IDLE_FLUSH_INTERVAL_MS);
        if dirty || flush_idle {
            if self.save() {
                self.pending_save = false;
                self.last_saved_ms = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn divisions_match_standard_and_custom_windows() {
        assert_eq!(compute_divisions(7.0 * 86_400.0), Some(7));
        assert_eq!(compute_divisions(5.0 * 3600.0), Some(5));
        assert_eq!(compute_divisions(3.0 * 3600.0), Some(3));
        assert_eq!(compute_divisions(30.0 * 86_400.0), Some(4));
        assert_eq!(compute_divisions(4.0 * 86_400.0), Some(4));
        assert_eq!(compute_divisions(1800.0), Some(4));
        assert_eq!(compute_divisions(24.0 * 3600.0), Some(4));
        assert_eq!(compute_divisions(14.0 * 86_400.0), Some(2));
        assert_eq!(compute_divisions(0.0), None);
        assert_eq!(compute_divisions(-10.0), None);
        assert_eq!(compute_divisions(f64::NAN), None);
    }

    #[test]
    fn timed_perfect_rate_ahead_and_fast_and_exhausted() {
        let now = parse_date_ms("2026-12-03T12:00:00Z").unwrap();
        let reset_at = format_iso_utc(now + 5 * 86_400 * 1000);

        // Ahead of pace: 85% left vs 71.4% ideal
        let ahead_bucket = json_obj! {
            "id" => "w1",
            "remainingPct" => 85,
            "usedPct" => 15,
            "resetAt" => reset_at.clone(),
            "windowSeconds" => 7 * 86_400,
        };
        let ahead = compute_perfect_rate(&ahead_bucket, &[], now).unwrap();
        assert_eq!(ahead.get_str("mode"), Some("timed"));
        assert_eq!(ahead.get_i64("divisions"), Some(7));
        assert_eq!(ahead.get_f64("idealRemainingPct"), Some(71.4));
        assert_eq!(ahead.get_f64("idealUsedPct"), Some(28.6));
        assert_eq!(ahead.get_str("paceStatus"), Some("ahead"));
        assert_eq!(ahead.get_bool("exhaustsBeforeReset"), Some(false));
        assert!(ahead.get_f64("projectedRemainingAtReset").unwrap() > 40.0);

        // Burning fast: 40% left (60% used in 2 days = 30%/day)
        let fast_bucket = json_obj! {
            "id" => "w2",
            "remainingPct" => 40,
            "usedPct" => 60,
            "resetAt" => reset_at.clone(),
            "windowSeconds" => 7 * 86_400,
        };
        let fast = compute_perfect_rate(&fast_bucket, &[], now).unwrap();
        assert_eq!(fast.get_str("paceStatus"), Some("fast"));
        assert_eq!(fast.get_bool("exhaustsBeforeReset"), Some(true));
        assert!(fast.get_f64("paceRatio").unwrap() > 2.0);
        let est_h = fast.get_f64("estHoursToEmpty").unwrap();
        assert!(est_h > 30.0 && est_h < 34.0, "estHoursToEmpty={}", est_h);
        assert!(fast.get_str("shortNote").unwrap().contains("at pace"));

        // Exhausted timed bucket
        let empty_bucket = json_obj! {
            "id" => "w3",
            "remainingPct" => 0,
            "usedPct" => 100,
            "resetAt" => reset_at,
            "windowSeconds" => 7 * 86_400,
        };
        let empty = compute_perfect_rate(&empty_bucket, &[], now).unwrap();
        assert_eq!(empty.get_str("paceStatus"), Some("exhausted"));
        assert_eq!(empty.get_f64("estHoursToEmpty"), Some(0.0));
        assert!(empty.get_str("summary").unwrap().contains("Limit reached"));
    }

    #[test]
    fn untimed_tracker_estimates_depletion_persists_and_resets_on_refill() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "uw_rate_test_{}_{}",
            std::process::id(),
            crate::time::now_ms()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);

        let mut tracker = RateTracker::new(tmp_dir.clone());
        let t0 = parse_date_ms("2026-12-01T10:00:00Z").unwrap();

        let make_prov = |rem: f64, used: f64| -> Vec<Json> {
            vec![json_obj! {
                "id" => "custom",
                "status" => "live",
                "sections" => vec![json_obj! {
                    "buckets" => vec![json_obj! {
                        "id" => "credits",
                        "remainingPct" => rem,
                        "usedPct" => used,
                        "resetAt" => Json::Null,
                        "windowSeconds" => Json::Null,
                    }]
                }]
            }]
        };

        // First sample: untimed bar at 80% -> no fabricated burn rate yet
        let mut provs0 = make_prov(80.0, 20.0);
        tracker.annotate_providers(&mut provs0, t0);
        let rate0 = provs0[0]
            .get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets").unwrap().as_array().unwrap()[0]
            .get("rate").unwrap();
        assert_eq!(rate0.get_str("mode"), Some("untimed"));
        assert!(rate0.get("burnPctPerHour").unwrap().is_null());

        // Reload from disk with a brand new tracker instance to verify persistence
        let mut tracker2 = RateTracker::new(tmp_dir.clone());
        let t1 = t0 + 2 * 3_600_000;
        let mut provs1 = make_prov(60.0, 40.0);
        tracker2.annotate_providers(&mut provs1, t1);
        let rate1 = provs1[0]
            .get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets").unwrap().as_array().unwrap()[0]
            .get("rate").unwrap();
        assert_eq!(rate1.get_f64("burnPctPerHour"), Some(10.0));
        assert_eq!(rate1.get_f64("estHoursToEmpty"), Some(6.0));
        assert_eq!(rate1.get_str("compactEta"), Some("~6h"));
        assert!(rate1.get_str("shortNote").unwrap().contains("~6h"));

        // Quota refills to 100% -> history resets cleanly without stale burn rate
        let t2 = t1 + 3_600_000;
        let mut provs2 = make_prov(100.0, 0.0);
        tracker2.annotate_providers(&mut provs2, t2);
        let rate2 = provs2[0]
            .get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets").unwrap().as_array().unwrap()[0]
            .get("rate").unwrap();
        assert!(rate2.get("burnPctPerHour").unwrap().is_null());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn skips_unlimited_and_pending_sync_buckets() {
        let now = parse_date_ms("2026-12-03T12:00:00Z").unwrap();
        let unlim = json_obj! { "id" => "u", "remainingPct" => 50, "unlimited" => true };
        assert_eq!(compute_perfect_rate(&unlim, &[], now), None);
        let pend = json_obj! { "id" => "p", "remainingPct" => 50, "pendingSync" => true };
        assert_eq!(compute_perfect_rate(&pend, &[], now), None);
        let missing = json_obj! { "id" => "m", "remainingPct" => Json::Null };
        assert_eq!(compute_perfect_rate(&missing, &[], now), None);
    }
}
