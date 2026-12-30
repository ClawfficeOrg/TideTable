use std::time::{SystemTime, UNIX_EPOCH};

/// Now as `2026-12-23T10:52:40Z`, the only timestamp form a todo file uses.
pub fn utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc(secs)
}

/// Seconds and nanoseconds since 1970, UTC.
pub(crate) type Timestamp = (i64, u32);

pub(crate) fn now() -> Timestamp {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (now.as_secs() as i64, now.subsec_nanos())
}

/// Parse `2026-12-23T10:52:40Z`, also with a fraction, an offset or no seconds. None when it
/// is malformed. A time without a zone is read as UTC, the only zone a todo file uses.
pub(crate) fn parse_ts(text: &str) -> Option<Timestamp> {
    let number = |s: &str, max: i64| {
        let ok = s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
        ok.then(|| s.parse().ok())?.filter(|n: &i64| *n <= max)
    };
    let (date, clock) = (text.get(..10)?, text.get(10..)?);
    let mut parts = date.split('-');
    let year = parts.next().filter(|y| y.len() == 4)?;
    let year: i64 = year.parse::<u16>().ok()?.into();
    let (month, day) = (number(parts.next()?, 12)?, number(parts.next()?, 31)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let longest = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if year < 1 || month < 1 || day < 1 || day > longest {
        return None;
    }
    // The inverse of the date arithmetic in `format_utc`.
    let (y, m) = (year - i64::from(month <= 2), (month + 9) % 12);
    let days =
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day
            - 1
            - 719_468;
    let mut secs = days * 86_400;
    if clock.is_empty() {
        return Some((secs, 0));
    }

    let clock = clock.strip_prefix(['T', ' '])?;
    let (clock, offset) = match clock.find(['Z', '+', '-']) {
        Some(at) => clock.split_at(at),
        None => (clock, "Z"),
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
    if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nanos = format!("{fraction:0<9}")[..9].parse().ok()?;
    let seconds = |hms: &str| {
        let mut parts = hms.split(':');
        let hours = number(parts.next()?, 23)?;
        let minutes = number(parts.next()?, 59)?;
        let secs = parts.next().map_or(Some(0), |s| number(s, 59))?;
        parts
            .next()
            .is_none()
            .then_some(hours * 3_600 + minutes * 60 + secs)
    };
    secs += seconds(clock)?;
    match offset.split_at(1) {
        ("Z", "") => {}
        ("+", hms) => secs -= seconds(hms)?,
        ("-", hms) => secs += seconds(hms)?,
        _ => return None,
    }
    Some((secs, nanos))
}

fn format_utc(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Civil date from a day count, in years that start on 1 March so the leap day comes last.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::{format_utc, parse_ts};

    #[test]
    fn dates_around_leap_days_and_year_ends() {
        for (secs, want) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_399, "2000-02-28T23:59:59Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (1_709_251_200, "2024-03-01T00:00:00Z"),
            (1_767_225_599, "2025-12-31T23:59:59Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(format_utc(secs), want);
            assert_eq!(parse_ts(want), Some((secs as i64, 0)));
        }
    }

    #[test]
    fn timestamps_with_offsets_fractions_and_mistakes() {
        let noon = parse_ts("2026-12-23T12:00:00Z");
        assert!(noon.is_some());
        for same in [
            "2026-12-23T12:00Z",
            "2026-12-23 12:00:00",
            "2026-12-23T14:30:00+02:30",
            "2026-12-23T07:00:00.0-05:00",
        ] {
            assert_eq!(parse_ts(same), noon, "{same}");
        }
        let half = parse_ts("2026-12-23T12:00:00.5Z").unwrap();
        assert_eq!(half, (noon.unwrap().0, 500_000_000));
        for bad in [
            "",
            "soon",
            "2026-02-29",
            "2026-13-01",
            "2026-12-23T",
            "2026-12-23T24:00:00Z",
            "2026-12-23T12:00:00.Z",
            "2026-12-23T12:00:00ZZ",
            "2026-12-23T1:00Z",
            "２026-12-23",
        ] {
            assert_eq!(parse_ts(bad), None, "{bad}");
        }
    }
}
