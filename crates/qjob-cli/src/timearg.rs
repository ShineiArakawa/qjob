//! Times and durations given on the command line.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use qjob_core::units::py_repr;

/// Reads a date or a date-time; without an offset it is local time in `zone`.
///
/// A date is midnight. A date without its year (`12-12`, `12-12T18:00`) takes the year that
/// `now` has in `zone`.
///
/// # Errors
///
/// The message for a value that is none of these forms.
pub fn parse_time(value: &str, now: Timestamp, zone: &TimeZone) -> Result<Timestamp, String> {
    let bad = || {
        format!(
            "Invalid time {}: use a date or a date-time such as 2026-12-12, 2026-12-12T18:00 \
             or 2026-12-12T18:00Z.",
            py_repr(value)
        )
    };
    let raw = value.trim();
    let dated;
    let raw = if lacks_year(raw) {
        dated = format!("{:04}-{raw}", zone.to_datetime(now).year());
        dated.as_str()
    } else {
        raw
    };
    let civil = if raw.len() == 10 {
        raw.parse::<Date>()
            .map(|d| d.at(0, 0, 0, 0))
            .map_err(|_| bad())?
    } else if let Ok(timestamp) = raw.parse::<Timestamp>() {
        return Ok(timestamp);
    } else {
        raw.parse::<DateTime>().map_err(|_| bad())?
    };
    zone.to_timestamp(civil).map_err(|_| bad())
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
        parse_time(value, now(), &jst()).unwrap().to_string()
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

    /// The form of the design's example, `--until 12-12T18:00`, takes the current local year.
    #[test]
    fn a_date_without_a_year_is_in_the_current_year() {
        assert_eq!(at("12-12T18:00"), "2026-12-12T09:00:00Z");
        assert_eq!(at("12-12"), "2026-12-11T15:00:00Z");
        // 2026-12-31 20:00 UTC is already 2027 in Tokyo.
        let new_year = "2026-12-31T20:00:00Z".parse().unwrap();
        assert_eq!(
            parse_time("01-02", new_year, &jst()).unwrap().to_string(),
            "2027-01-01T15:00:00Z"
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
            assert!(parse_time(bad, now(), &jst()).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_time("soon", now(), &jst()).unwrap_err(),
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
