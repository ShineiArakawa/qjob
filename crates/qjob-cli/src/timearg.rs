//! Times and durations given on the command line.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use qjob_core::units::py_repr;

/// Which occurrence a date without its year stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Yearless {
    /// The next one, as for a deadline.
    Next,
    /// The latest one, as for the start of a period.
    Last,
}

/// Reads a date or a date-time; without an offset it is local time in `zone`.
///
/// A date is midnight. A date without its year (`12-12`, `12-12T18:00`) is, as `yearless` asks,
/// its first occurrence after `now` or its last one up to `now`: in the year `now` has in `zone`,
/// or the year after or before.
///
/// # Errors
///
/// The message for a value that is none of these forms, and for 29 February without its year
/// when the year it falls in has none.
pub fn parse_time(
    value: &str,
    now: Timestamp,
    zone: &TimeZone,
    yearless: Yearless,
) -> Result<Timestamp, String> {
    let bad = || {
        format!(
            "Invalid time {}: use a date or a date-time such as 2026-12-12, 2026-12-12T18:00 \
             or 2026-12-12T18:00Z.",
            py_repr(value)
        )
    };
    let raw = value.trim();
    if !lacks_year(raw) {
        return dated(raw, zone).ok_or_else(bad);
    }
    let local = zone.to_datetime(now);
    let (this, other) = match yearless {
        Yearless::Next => (local.year(), local.year() + 1),
        Yearless::Last => (local.year(), local.year() - 1),
    };
    let in_year = |year: i16| dated(&format!("{year:04}-{raw}"), zone);
    let wanted = |time: Timestamp| match yearless {
        Yearless::Next => time > now,
        Yearless::Last => time <= now,
    };
    let feb_29 = raw.starts_with("02-29");
    let year = match in_year(this) {
        Some(time) if wanted(time) => return Ok(time),
        Some(_) => other,
        // This year has none; one would be still to come in January and February.
        None if feb_29 => {
            if (local.month() <= 2) == (yearless == Yearless::Next) {
                this
            } else {
                other
            }
        }
        None => return Err(bad()),
    };
    in_year(year).ok_or_else(|| {
        if feb_29 {
            format!(
                "Invalid time {}: {year} has no 29 February; give the year.",
                py_repr(value)
            )
        } else {
            bad()
        }
    })
}

/// Reads a date or a date-time with its year.
fn dated(raw: &str, zone: &TimeZone) -> Option<Timestamp> {
    let civil = if raw.len() == 10 {
        raw.parse::<Date>().ok()?.at(0, 0, 0, 0)
    } else if let Ok(timestamp) = raw.parse::<Timestamp>() {
        return Some(timestamp);
    } else {
        raw.parse::<DateTime>().ok()?
    };
    zone.to_timestamp(civil).ok()
}

/// Whether `raw` starts with `MM-DD` and goes on, if at all, with the time.
fn lacks_year(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 5
        && bytes[..5].iter().enumerate().all(|(i, b)| {
            if i == 2 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
        && matches!(bytes.get(5), None | Some(b'T' | b't' | b' '))
}

/// Reads a duration such as `3d`, `12h`, `90m` or `1d12h` into seconds.
///
/// Each of `d`, `h` and `m` comes at most once and in that order, with a whole number.
///
/// # Errors
///
/// The message for another form, a duration of zero, or one that does not fit in `u32`.
pub fn parse_duration(value: &str) -> Result<u32, String> {
    let shown = py_repr(value);
    let bad = || {
        format!(
            "Invalid duration {shown}: use whole numbers of days, hours and minutes such as \
             3d, 12h, 90m or 1d12h."
        )
    };
    let too_long = || format!("Invalid duration {shown}: it is too long.");
    let mut rest = value.trim();
    let mut units = [('d', 86_400_u32), ('h', 3_600), ('m', 60)].as_slice();
    let mut total = 0_u32;
    if rest.is_empty() {
        return Err(bad());
    }
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let unit = rest[digits..]
            .chars()
            .next()
            .map(|c| c.to_ascii_lowercase());
        let at = units.iter().position(|(name, _)| Some(*name) == unit);
        let (Some(at), true) = (at, digits > 0) else {
            return Err(bad());
        };
        let amount: u32 = rest[..digits].parse().map_err(|_| too_long())?;
        total = amount
            .checked_mul(units[at].1)
            .and_then(|seconds| total.checked_add(seconds))
            .ok_or_else(too_long)?;
        units = &units[at + 1..];
        rest = &rest[digits + 1..];
    }
    if total == 0 {
        return Err(format!(
            "Invalid duration {shown}: it must be longer than 0."
        ));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use jiff::tz::Offset;

    use super::*;

    fn jst() -> TimeZone {
        TimeZone::fixed(Offset::constant(9))
    }

    /// 2026-12-05 12:00 in Tokyo.
    fn now() -> Timestamp {
        "2026-12-05T03:00:00Z".parse().unwrap()
    }

    fn at(value: &str) -> String {
        parse_time(value, now(), &jst(), Yearless::Next)
            .unwrap()
            .to_string()
    }

    /// `value` read at `now` in Tokyo, as `yearless` says.
    fn read(value: &str, now: &str, yearless: Yearless) -> Result<String, String> {
        parse_time(value, now.parse().unwrap(), &jst(), yearless).map(|t| t.to_string())
    }

    #[test]
    fn a_date_is_local_midnight() {
        assert_eq!(at("2026-12-12"), "2026-12-11T15:00:00Z");
    }

    #[test]
    fn a_date_time_without_an_offset_is_local() {
        assert_eq!(at("2026-12-12T18:00"), "2026-12-12T09:00:00Z");
        assert_eq!(at(" 2026-12-12 18:00:30 "), "2026-12-12T09:00:30Z");
    }

    #[test]
    fn an_offset_is_taken_as_given() {
        assert_eq!(at("2026-12-12T18:00Z"), "2026-12-12T18:00:00Z");
        assert_eq!(at("2026-12-12T18:00+09:00"), "2026-12-12T09:00:00Z");
        assert_eq!(at("2026-12-12T18:00:00-05:00"), "2026-12-12T23:00:00Z");
    }

    /// The form of the design's example, `--until 12-12T18:00`, takes the current local year
    /// while that date is still to come.
    #[test]
    fn a_date_without_a_year_is_in_the_current_year() {
        assert_eq!(at("12-12T18:00"), "2026-12-12T09:00:00Z");
        assert_eq!(at("12-12"), "2026-12-11T15:00:00Z");
        // 2026-12-31 20:00 UTC is already 2027 in Tokyo.
        let new_year = "2026-12-31T20:00:00Z".parse().unwrap();
        assert_eq!(
            parse_time("01-02", new_year, &jst(), Yearless::Next)
                .unwrap()
                .to_string(),
            "2027-01-01T15:00:00Z"
        );
    }

    /// A deadline is the next time the date comes: in late December, `01-10` is in January.
    #[test]
    fn a_deadline_without_a_year_is_the_next_one() {
        // 2026-12-05 12:00 in Tokyo.
        let now = "2026-12-05T03:00:00Z";
        for (value, expected) in [
            ("12-12T18:00", "2026-12-12T09:00:00Z"),
            ("01-10", "2027-01-09T15:00:00Z"),
            ("12-05T13:00", "2026-12-05T04:00:00Z"),
            ("12-05T12:00", "2027-12-05T03:00:00Z"),
            ("12-05T11:00", "2027-12-05T02:00:00Z"),
            ("01-10T00:00Z", "2027-01-10T00:00:00Z"),
        ] {
            assert_eq!(
                read(value, now, Yearless::Next).as_deref(),
                Ok(expected),
                "{value}"
            );
        }
    }

    /// The start of a period is the latest time the date came: in early January, `12-20` is in
    /// December.
    #[test]
    fn a_start_without_a_year_is_the_last_one() {
        // 2027-01-05 12:00 in Tokyo.
        let now = "2027-01-05T03:00:00Z";
        for (value, expected) in [
            ("01-02", "2027-01-01T15:00:00Z"),
            ("12-20", "2026-12-19T15:00:00Z"),
            ("01-05T12:00", "2027-01-05T03:00:00Z"),
            ("01-05T13:00", "2026-01-05T04:00:00Z"),
            ("01-05T11:00", "2027-01-05T02:00:00Z"),
            ("12-20T00:00Z", "2026-12-20T00:00:00Z"),
        ] {
            assert_eq!(
                read(value, now, Yearless::Last).as_deref(),
                Ok(expected),
                "{value}"
            );
        }
    }

    /// 29 February is refused when the year it falls in has none.
    #[test]
    fn the_29th_of_february_needs_a_leap_year() {
        let refused =
            |year| format!("Invalid time '02-29': {year} has no 29 February; give the year.");
        // In December 2026 the next one would be in 2027, the last one in 2026.
        let now = "2026-12-05T03:00:00Z";
        assert_eq!(read("02-29", now, Yearless::Next), Err(refused(2027)));
        assert_eq!(read("02-29", now, Yearless::Last), Err(refused(2026)));
        // In January 2028 the next one is this year's, the last one in 2027.
        let now = "2028-01-15T03:00:00Z";
        assert_eq!(
            read("02-29", now, Yearless::Next).as_deref(),
            Ok("2028-02-28T15:00:00Z")
        );
        assert_eq!(read("02-29", now, Yearless::Last), Err(refused(2027)));
        // In March 2028 the next one would be in 2029, the last one is this year's.
        let now = "2028-03-01T03:00:00Z";
        assert_eq!(read("02-29", now, Yearless::Next), Err(refused(2029)));
        assert_eq!(
            read("02-29T18:00", now, Yearless::Last).as_deref(),
            Ok("2028-02-29T09:00:00Z")
        );
        // A day that no year has is just invalid.
        assert!(
            read("02-30", now, Yearless::Next)
                .unwrap_err()
                .starts_with("Invalid time '02-30': use a date"),
        );
    }

    #[test]
    fn bad_times_are_rejected() {
        for bad in [
            "",
            "  ",
            "tomorrow",
            "2026-13-45",
            "18:00",
            "3d",
            "1-02",
            "12-12x",
        ] {
            assert!(
                parse_time(bad, now(), &jst(), Yearless::Next).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(
            parse_time("soon", now(), &jst(), Yearless::Next).unwrap_err(),
            "Invalid time 'soon': use a date or a date-time such as 2026-12-12, \
             2026-12-12T18:00 or 2026-12-12T18:00Z."
        );
    }

    #[test]
    fn durations_are_seconds() {
        assert_eq!(parse_duration("3d"), Ok(259_200));
        assert_eq!(parse_duration("12h"), Ok(43_200));
        assert_eq!(parse_duration("90m"), Ok(5_400));
        assert_eq!(parse_duration("1d12h"), Ok(129_600));
        assert_eq!(parse_duration(" 2D3H4M "), Ok(183_840));
    }

    #[test]
    fn bad_durations_are_rejected() {
        for bad in [
            "", " ", "h", "3", "3x", "1.5h", "-1h", "+1h", "1h1d", "1d1d", "1d 12h", "d1",
        ] {
            assert_eq!(
                parse_duration(bad),
                Err(format!(
                    "Invalid duration {}: use whole numbers of days, hours and minutes such \
                     as 3d, 12h, 90m or 1d12h.",
                    qjob_core::units::py_repr(bad)
                )),
                "{bad:?}"
            );
        }
        for zero in ["0h", "0d0h0m"] {
            assert_eq!(
                parse_duration(zero),
                Err(format!(
                    "Invalid duration '{zero}': it must be longer than 0."
                )),
            );
        }
        assert_eq!(
            parse_duration("50000d"),
            Err("Invalid duration '50000d': it is too long.".into())
        );
    }
}
