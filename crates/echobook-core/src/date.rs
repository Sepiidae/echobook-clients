//! Whole days since 1970-01-01 (UTC), the unit licence expiry dates use.

use std::time::{SystemTime, UNIX_EPOCH};

/// Today, in days since the Unix epoch (UTC).
pub fn today() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    u32::try_from(secs / 86_400).unwrap_or(u32::MAX)
}

/// Days since the epoch for a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
pub fn days_from_civil(year: i32, month: u32, day: u32) -> Option<u32> {
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = i64::from(if month <= 2 { year - 1 } else { year });
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    u32::try_from(era * 146_097 + doe - 719_468).ok()
}

/// The date for a day number: `(year, month, day)`.
pub fn civil_from_days(days: u32) -> (i32, u32, u32) {
    let z = i64::from(days) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    (year, month, day)
}

/// Parse `YYYY-MM-DD`.
pub fn parse_ymd(text: &str) -> Option<u32> {
    let mut parts = text.trim().splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    days_from_civil(year, month, day)
}

pub fn format_ymd(days: u32) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Milliseconds since the epoch for an RFC 3339 / ISO 8601 time such as
/// `2024-05-01T12:30:00Z`, `2024-05-01T12:30:00.123+02:00` or `2024-05-01T12:30:00` (taken as
/// UTC, as Kavita writes them).
pub fn parse_rfc3339_ms(text: &str) -> Option<i64> {
    let t = text.trim();
    let (date, time) = t.split_once(['T', 't', ' '])?;
    let days = i64::from(parse_ymd(date)?);
    let (clock, offset_secs) = match time.find(['Z', 'z', '+', '-']) {
        Some(i) => {
            let (clock, zone) = time.split_at(i);
            let offset = match zone {
                "Z" | "z" => 0,
                _ => {
                    let sign = if zone.starts_with('-') { -1 } else { 1 };
                    let (h, m) = zone[1..].split_once(':').unwrap_or((&zone[1..], "0"));
                    sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60)
                }
            };
            (clock, offset)
        }
        None => (time, 0),
    };
    let mut parts = clock.splitn(3, ':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next().unwrap_or("0").parse().ok()?;
    if h > 23 || m > 59 || !(0.0..61.0).contains(&sec) {
        return None;
    }
    let secs = days * 86_400 + h * 3600 + m * 60 - offset_secs;
    Some(secs * 1000 + (sec * 1000.0).round() as i64)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2000, 3, 1), Some(11_017));
        assert_eq!(parse_ymd("2027-01-01"), Some(20_819));
        assert_eq!(format_ymd(20_819), "2027-01-01");
    }

    #[test]
    fn round_trip() {
        for d in (0..80_000).step_by(37) {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), Some(d));
        }
    }

    #[test]
    fn rfc3339_server_times() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.123456Z"), Some(1123));
        assert_eq!(parse_rfc3339_ms("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("1970-01-01T00:00:00.5-00:30"),
            Some(1_800_500)
        );
        assert_eq!(parse_rfc3339_ms("2027-01-01"), None);
        assert_eq!(parse_rfc3339_ms("nope"), None);
    }

    #[test]
    fn invalid_dates() {
        assert_eq!(parse_ymd("2027-02-29"), None);
        assert_eq!(parse_ymd("2027-13-01"), None);
        assert_eq!(parse_ymd("nope"), None);
        assert!(parse_ymd("2028-02-29").is_some());
    }

    #[test]
    fn rfc3339_times() {
        assert_eq!(parse_rfc3339_ms("1970-01-02T00:00:00Z"), Some(86_400_000));
        assert_eq!(parse_rfc3339_ms("1970-01-01T01:00:00.5+01:00"), Some(500));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01"), Some(1000));
        assert_eq!(parse_rfc3339_ms("yesterday"), None);
    }
}
