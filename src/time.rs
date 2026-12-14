use std::time::{SystemTime, UNIX_EPOCH};

pub const MIN_VALID_TIMESTAMP_MS: i64 = 1_577_836_800_000; // 2020-01-01T00:00:00.000Z

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Howard Hinnant's algorithm: days since 1970-01-01 from proleptic Gregorian (y, m, d).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + (doe as i64) - 719468
}

/// Inverse of `days_from_civil`: returns (year, month 1..=12, day 1..=31).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

pub fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub fn utc_ms_from_ymdhms(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    min: u32,
    sec: u32,
    ms: u32,
) -> i64 {
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + (hour as i64) * 3600 + (min as i64) * 60 + (sec as i64);
    secs * 1000 + (ms as i64)
}

pub fn ymdhms_from_utc_ms(epoch_ms: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let secs = epoch_ms.div_euclid(1000);
    let ms = epoch_ms.rem_euclid(1000) as u32;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    (y, m, d, hour, min, sec, ms)
}

pub fn format_iso_utc(epoch_ms: i64) -> String {
    let (y, m, d, h, mi, s, ms) = ymdhms_from_utc_ms(epoch_ms);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y, m, d, h, mi, s, ms
    )
}

/// Strictly validates YYYY-MM-DD (no rollover like Feb 31).
pub fn parse_ymd_strict(s: &str) -> Option<(i64, u32, u32)> {
    let b = s.trim().as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = std::str::from_utf8(&b[0..4]).ok()?.parse().ok()?;
    let m: u32 = std::str::from_utf8(&b[5..7]).ok()?.parse().ok()?;
    let d: u32 = std::str::from_utf8(&b[8..10]).ok()?.parse().ok()?;
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some((y, m, d))
}

/// Parses ISO-8601 date/time strings (including fractional seconds and Z / +HH:MM / -HH:MM offsets)
/// as well as RFC 2822 / HTTP-date strings (e.g. "Mon, 14 Dec 2026 00:00:00 GMT").
pub fn parse_date_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    // Try ISO-8601: YYYY-MM-DD([T ]HH:MM(:SS(.fff...)?)?(Z|[+-]HH:?MM)?)?
    if s.len() >= 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        if let Some((y, m, d)) = parse_ymd_strict(&s[0..10]) {
            if s.len() == 10 {
                return Some(utc_ms_from_ymdhms(y, m, d, 0, 0, 0, 0));
            }
            let rest = &s[10..];
            let sep = rest.as_bytes()[0];
            if sep != b'T' && sep != b't' && sep != b' ' {
                return None;
            }
            let t = &rest[1..];
            if t.len() < 5 || t.as_bytes()[2] != b':' {
                return None;
            }
            let hh: u32 = t[0..2].parse().ok()?;
            let mm: u32 = t[3..5].parse().ok()?;
            if hh > 23 || mm > 59 {
                return None;
            }
            let mut idx = 5;
            let mut ss: u32 = 0;
            let mut ms: u32 = 0;
            if idx < t.len() && t.as_bytes()[idx] == b':' {
                if idx + 3 > t.len() {
                    return None;
                }
                ss = t[idx + 1..idx + 3].parse().ok()?;
                if ss > 60 {
                    return None;
                }
                idx += 3;
                if idx < t.len() && t.as_bytes()[idx] == b'.' {
                    idx += 1;
                    let frac_start = idx;
                    while idx < t.len() && t.as_bytes()[idx].is_ascii_digit() {
                        idx += 1;
                    }
                    let frac = &t[frac_start..idx];
                    if !frac.is_empty() {
                        let mut scale = 100u32;
                        for &ch in frac.as_bytes().iter().take(3) {
                            ms += (ch - b'0') as u32 * scale;
                            scale /= 10;
                        }
                    }
                }
            }
            let mut tz_offset_ms: i64 = 0;
            let tz = t[idx..].trim();
            if !tz.is_empty() && tz != "Z" && tz != "z" {
                let sign = match tz.as_bytes()[0] {
                    b'+' => 1i64,
                    b'-' => -1i64,
                    _ => return None,
                };
                let tz_digits = &tz[1..];
                let (tzh, tzm): (i64, i64) = if tz_digits.len() == 5 && tz_digits.as_bytes()[2] == b':' {
                    (tz_digits[0..2].parse().ok()?, tz_digits[3..5].parse().ok()?)
                } else if tz_digits.len() == 4 {
                    (tz_digits[0..2].parse().ok()?, tz_digits[2..4].parse().ok()?)
                } else if tz_digits.len() == 2 {
                    (tz_digits[0..2].parse().ok()?, 0)
                } else {
                    return None;
                };
                tz_offset_ms = sign * (tzh * 3600 + tzm * 60) * 1000;
            }
            return Some(utc_ms_from_ymdhms(y, m, d, hh, mm, ss.min(59), ms) - tz_offset_ms);
        }
    }

    // Try HTTP / RFC 2822 date: "Mon, 14 Dec 2026 00:00:00 GMT"
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() >= 5 {
        let offset = if parts[0].ends_with(',') { 1 } else { 0 };
        if parts.len() >= offset + 4 {
            let day: u32 = parts[offset].parse().ok()?;
            let month = match parts[offset + 1].to_ascii_lowercase().as_str() {
                "jan" => 1,
                "feb" => 2,
                "mar" => 3,
                "apr" => 4,
                "may" => 5,
                "jun" => 6,
                "jul" => 7,
                "aug" => 8,
                "sep" => 9,
                "oct" => 10,
                "nov" => 11,
                "dec" => 12,
                _ => return None,
            };
            let year: i64 = parts[offset + 2].parse().ok()?;
            let hms: Vec<&str> = parts[offset + 3].split(':').collect();
            if hms.len() == 3 {
                let hh: u32 = hms[0].parse().ok()?;
                let mm: u32 = hms[1].parse().ok()?;
                let ss: u32 = hms[2].parse().ok()?;
                if day >= 1 && day <= days_in_month(year, month) && hh < 24 && mm < 60 && ss <= 60 {
                    return Some(utc_ms_from_ymdhms(year, month, day, hh, mm, ss.min(59), 0));
                }
            }
        }
    }
    None
}

/// Matches JS `toTimestampMs(value)`: accepts numbers (seconds <= 1e11 or ms > 1e11) or strings,
/// rejecting values <= 0 or before 2020-01-01T00:00:00Z.
pub fn to_timestamp_ms_json(val: &crate::json::Json) -> Option<i64> {
    match val {
        crate::json::Json::Num(n) => to_timestamp_ms_num(*n),
        crate::json::Json::Str(s) => to_timestamp_ms_str(s),
        _ => None,
    }
}

pub fn to_timestamp_ms_num(n: f64) -> Option<i64> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let ms = if n > 1e11 {
        n.round() as i64
    } else {
        (n * 1000.0).round() as i64
    };
    if ms < MIN_VALID_TIMESTAMP_MS {
        None
    } else {
        Some(ms)
    }
}

pub fn to_timestamp_ms_str(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        if let Some(ms) = to_timestamp_ms_num(n) {
            return Some(ms);
        }
    }
    let ms = parse_date_ms(trimmed)?;
    if ms < MIN_VALID_TIMESTAMP_MS {
        None
    } else {
        Some(ms)
    }
}

pub fn to_iso_string_json(val: &crate::json::Json) -> Option<String> {
    to_timestamp_ms_json(val).map(format_iso_utc)
}

pub fn to_iso_string_ms(ms: i64) -> Option<String> {
    if ms < MIN_VALID_TIMESTAMP_MS {
        None
    } else {
        Some(format_iso_utc(ms))
    }
}

/// Matches JS `addUtcMonthsClamped(date, months, anchorDay)`.
pub fn add_utc_months_clamped(epoch_ms: i64, months: i64, anchor_day: Option<u32>) -> i64 {
    let (y, m, d, h, mi, s, ms) = ymdhms_from_utc_ms(epoch_ms);
    let total_m = (y * 12 + (m as i64 - 1)) + months;
    let ny = total_m.div_euclid(12);
    let nm = (total_m.rem_euclid(12) + 1) as u32;
    let wanted_day = anchor_day.unwrap_or(d);
    let nd = wanted_day.min(days_in_month(ny, nm));
    utc_ms_from_ymdhms(ny, nm, nd, h, mi, s, ms)
}

/// Matches JS `formatDurationMs(diffMs)`.
pub fn format_duration_ms(diff_ms: i64) -> String {
    if diff_ms <= 0 {
        return "Now".to_string();
    }
    let total_sec = (diff_ms + 500) / 1000; // JS Math.round(diffMs / 1000)
    if total_sec < 60 {
        return format!("{}s", total_sec.max(1));
    }
    let total_min = total_sec / 60;
    let days = total_min / (60 * 24);
    let hours = (total_min % (60 * 24)) / 60;
    let mins = total_min % 60;
    if days > 0 {
        if hours > 0 {
            format!("{}d {}h", days, hours)
        } else {
            format!("{}d", days)
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{}h {}m", hours, mins)
        } else {
            format!("{}h", hours)
        }
    } else {
        format!("{}m", mins)
    }
}

pub fn format_reset_countdown(reset_iso: &str, now: i64) -> String {
    match to_timestamp_ms_str(reset_iso) {
        Some(target) => format_duration_ms(target - now),
        None => String::new(),
    }
}

/// Matches JS `formatWindowLabel(seconds)`.
pub fn format_window_label(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "Quota Window".to_string();
    }
    if seconds < 3600.0 {
        return format!("{}m Window", (seconds / 60.0).round() as i64);
    }
    let hours = seconds / 3600.0;
    if hours < 24.0 {
        return format!("{}h Window", hours.round() as i64);
    }
    let days = (hours / 24.0).round() as i64;
    if days == 7 {
        "Weekly Limit".to_string()
    } else if days == 30 || days == 31 {
        "Monthly Limit".to_string()
    } else {
        format!("{}d Limit", days)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_and_iso_roundtrip() {
        let ms = parse_date_ms("2026-12-14T00:45:54.123Z").unwrap();
        assert_eq!(format_iso_utc(ms), "2026-12-14T00:45:54.123Z");
        let ms2 = parse_date_ms("2026-12-14T02:45:54+02:00").unwrap();
        assert_eq!(format_iso_utc(ms2), "2026-12-14T00:45:54.000Z");
    }

    #[test]
    fn month_clamping() {
        let jan31 = parse_date_ms("2026-01-31T12:00:00Z").unwrap();
        let feb28 = add_utc_months_clamped(jan31, 1, Some(31));
        assert_eq!(format_iso_utc(feb28), "2026-02-28T12:00:00.000Z");
        let mar31 = add_utc_months_clamped(jan31, 2, Some(31));
        assert_eq!(format_iso_utc(mar31), "2026-03-31T12:00:00.000Z");
    }

    #[test]
    fn durations_and_labels() {
        assert_eq!(format_duration_ms(0), "Now");
        assert_eq!(format_duration_ms(45_000), "45s");
        assert_eq!(format_duration_ms(90 * 60_000), "1h 30m");
        assert_eq!(format_duration_ms(3 * 86_400_000 + 2 * 3_600_000), "3d 2h");
        assert_eq!(format_window_label(18000.0), "5h Window");
        assert_eq!(format_window_label(604800.0), "Weekly Limit");
    }
}
