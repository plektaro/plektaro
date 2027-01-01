// SPDX-License-Identifier: MIT
//! The times people write in events and rules: RFC 3339 in UTC (`expires`, `from`) and ISO 8601 durations
//! (`valid_for`), both to milliseconds.

/// Milliseconds since 1970-01-01 UTC of `YYYY-MM-DDTHH:MM:SS[.fff]Z`. Other offsets than `Z` are refused: the RFC asks
/// for UTC.
pub fn rfc3339_ms(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' || !matches!(bytes[bytes.len() - 1], b'Z' | b'z') {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let part = text.get(range)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let millis = match &text[19..text.len() - 1] {
        "" => 0,
        fraction if fraction.starts_with('.') && fraction.len() > 1 => {
            let digits = &fraction[1..];
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            format!("{digits:0<3}")[..3].parse().ok()?
        }
        _ => return None,
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    if day > days_in_month[month as usize - 1] || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y / 400;
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis)
}

/// A time in milliseconds since 1970-01-01 UTC, to the second, as people read it: `2027-01-01 15:04:05 UTC`.
pub fn utc(ms: u64) -> String {
    let seconds = ms / 1000 % 86_400;
    format!("{} {:02}:{:02}:{:02} UTC", day(ms), seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// The day of a time in milliseconds since 1970-01-01 UTC, as `YYYY-MM-DD`.
pub fn day(ms: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let days = ms / 86_400_000 + 719_468;
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let (year, month) = match month < 10 {
        true => (year_of_era + era * 400, month + 3),
        false => (year_of_era + era * 400 + 1, month - 9),
    };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Milliseconds of an ISO 8601 duration of days and time: `P1D`, `PT1H`, `PT30M`, `P1DT12H`, `PT90S`. Years, months
/// and weeks are refused: their length depends on the calendar.
pub fn duration_ms(text: &str) -> Option<u64> {
    let rest = text.strip_prefix('P')?;
    let (date, time) = match rest.split_once('T') {
        Some((date, time)) if !time.is_empty() => (date, Some(time)),
        Some(_) => return None,
        None => (rest, None),
    };
    let mut total: u64 = 0;
    let mut any = false;
    let mut take = |part: &str, units: &[(char, u64)]| -> Option<()> {
        let mut number = String::new();
        let mut allowed = units.iter();
        for c in part.chars() {
            if c.is_ascii_digit() {
                number.push(c);
                continue;
            }
            let (_, ms) = allowed.by_ref().find(|(unit, _)| *unit == c)?;
            total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(*ms)?)?;
            number.clear();
            any = true;
        }
        number.is_empty().then_some(())
    };
    take(date, &[('D', 86_400_000)])?;
    if let Some(time) = time {
        take(time, &[('H', 3_600_000), ('M', 60_000), ('S', 1000)])?;
    }
    any.then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read() {
        assert_eq!(rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339_ms("2026-12-19T12:00:00Z"), Some(1_797_681_600_000));
        assert_eq!(rfc3339_ms("2026-12-19T12:00:00.5Z"), Some(1_797_681_600_500));
        assert_eq!(rfc3339_ms("2024-02-29T00:00:00Z"), Some(1_709_164_800_000));
        for bad in ["2023-02-29T00:00:00Z", "2026-12-19T12:00:00+01:00", "2026-12-19 12:00:00Z", "2026-13-01T00:00:00Z"]
        {
            assert_eq!(rfc3339_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn days_are_written() {
        for text in ["1970-01-01", "2024-02-29", "2024-03-01", "2026-12-25", "2026-12-31", "2100-02-28"] {
            let ms = rfc3339_ms(&format!("{text}T23:59:59Z")).unwrap();
            assert_eq!(day(ms), text);
            assert_eq!(utc(ms - ms % 86_400_000 + 3_723_999), format!("{text} 01:02:03 UTC"));
        }
    }

    #[test]
    fn durations_are_read() {
        assert_eq!(duration_ms("PT1H"), Some(3_600_000));
        assert_eq!(duration_ms("PT30M"), Some(1_800_000));
        assert_eq!(duration_ms("P1DT12H"), Some(129_600_000));
        assert_eq!(duration_ms("PT90S"), Some(90_000));
        for bad in ["P", "PT", "1H", "P1M", "P1W", "PT1H30", "PTH", "PT1M1H"] {
            assert_eq!(duration_ms(bad), None, "{bad}");
        }
    }
}
