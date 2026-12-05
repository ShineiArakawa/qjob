//! Parsers and formatters for memory, walltime and priority values.

use std::fmt::Write as _;

use crate::directive::DirectiveError;

/// Largest number the database stores in an `integer` column.
pub const DB_INT_MAX: u32 = i32::MAX.unsigned_abs();

/// Parses a memory size such as `16G` into megabytes (at least 1).
///
/// A bare number is bytes. Units are `K`, `M`, `G`, `T` (powers of 1024, case-insensitive)
/// with an optional trailing `B`.
///
/// # Errors
///
/// Returns [`DirectiveError::Invalid`] if the text is not a memory size or does not fit in `u32`.
pub fn parse_mem_mb(s: &str) -> Result<u32, DirectiveError> {
    let invalid = || {
        DirectiveError::Invalid(format!(
            "Invalid --mem value: {}  (e.g. 8G, 512M, 2048)",
            py_repr(s)
        ))
    };
    let (amount, unit) = split_mem(s.trim()).ok_or_else(invalid)?;
    let multiplier = match unit {
        'K' => 1.0 / 1024.0,
        'M' => 1.0,
        'G' => 1024.0,
        'T' => 1024.0 * 1024.0,
        _ => 1.0 / 1024.0 / 1024.0,
    };
    let mb = (amount * multiplier).trunc();
    if mb >= f64::from(u32::MAX) + 1.0 {
        return Err(invalid());
    }
    // `mb` is a finite, non-negative whole number below 2^32 here.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok((mb as u32).max(1))
}

/// Splits `<number>[ws][KMGT][B]` into the number and an upper-case unit (`'\0'` for none).
fn split_mem(s: &str) -> Option<(f64, char)> {
    let digits = |t: &str| t.bytes().take_while(u8::is_ascii_digit).count();
    let mut end = digits(s);
    if end == 0 {
        return None;
    }
    if s[end..].starts_with('.') {
        let frac = digits(&s[end + 1..]);
        if frac == 0 {
            return None;
        }
        end += 1 + frac;
    }
    let amount = s[..end].parse().ok()?;
    let rest = s[end..].trim_start();
    let (unit, rest) = match rest.chars().next() {
        Some(c) if "KMGTkmgt".contains(c) => (c.to_ascii_uppercase(), &rest[1..]),
        _ => ('\0', rest),
    };
    let rest = rest.strip_prefix(['B', 'b']).unwrap_or(rest);
    rest.is_empty().then_some((amount, unit))
}

/// Parses `HH:MM:SS` or `MM:SS` into seconds.
///
/// # Errors
///
/// Returns [`DirectiveError::Invalid`] for a malformed value, minutes or seconds outside 0-59,
/// or a total that is negative or does not fit in `u32`.
pub fn parse_walltime_sec(s: &str) -> Result<u32, DirectiveError> {
    let invalid = |detail: String| DirectiveError::Invalid(detail);
    let parts: Option<Vec<i128>> = s.trim().split(':').map(parse_py_int).collect();
    let Some(parts) = parts else {
        return Err(invalid(format!(
            "Invalid --walltime: {}  (e.g. 02:30:00)",
            py_repr(s)
        )));
    };
    let (h, m, sec) = match parts[..] {
        [h, m, sec] => (h, m, sec),
        [m, sec] => (0, m, sec),
        _ => {
            return Err(invalid(format!(
                "Invalid --walltime format: {}",
                py_repr(s)
            )));
        }
    };
    if !((0..60).contains(&m) && (0..60).contains(&sec)) {
        return Err(invalid(format!(
            "Invalid --walltime value: {}. Minutes and seconds must be 0\u{2013}59.",
            py_repr(s)
        )));
    }
    h.checked_mul(3600)
        .and_then(|h| u32::try_from(h + m * 60 + sec).ok())
        .ok_or_else(|| {
            invalid(format!(
                "Invalid --walltime value: {}. Total must fit in 0\u{2013}{} seconds.",
                py_repr(s),
                u32::MAX
            ))
        })
}

/// Parses `low`, `normal`, `high` or an integer in 0..=100 into a priority.
///
/// # Errors
///
/// Returns [`DirectiveError::Invalid`] for any other value.
pub fn parse_priority(s: &str) -> Result<u8, DirectiveError> {
    match s {
        "low" => return Ok(20),
        "normal" => return Ok(50),
        "high" => return Ok(80),
        _ => {}
    }
    let Some(n) = parse_py_int(s) else {
        return Err(DirectiveError::Invalid(format!(
            "--priority must be low/normal/high or 0\u{2013}100, got {}",
            py_repr(s)
        )));
    };
    u8::try_from(n)
        .ok()
        .filter(|p| *p <= 100)
        .ok_or_else(|| DirectiveError::Invalid(format!("--priority must be 0\u{2013}100, got {n}")))
}

/// Formats walltime seconds as `HH:MM:SS`, or an em dash when unlimited.
#[must_use]
pub fn format_walltime(sec: Option<u32>) -> String {
    match sec {
        None => "\u{2014}".to_owned(),
        Some(sec) => format!("{:02}:{:02}:{:02}", sec / 3600, sec % 3600 / 60, sec % 60),
    }
}

/// Parses an integer the way Python's `int()` does: surrounding whitespace, a sign, and
/// single underscores between digits are accepted. `None` on bad input or `i128` overflow.
pub(crate) fn parse_py_int(s: &str) -> Option<i128> {
    let t = s.trim();
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    if body.is_empty()
        || body.starts_with('_')
        || body.ends_with('_')
        || body.contains("__")
        || !body.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let mut n: i128 = 0;
    for d in body.bytes().filter(u8::is_ascii_digit) {
        n = n.checked_mul(10)?.checked_add(i128::from(d - b'0'))?;
    }
    Some(if negative { -n } else { n })
}

/// Renders a string like Python's `repr()` (quotes and escapes) for error messages.
#[must_use]
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let cp = u32::from(c);
                if cp <= 0xff {
                    let _ = write!(out, "\\x{cp:02x}");
                } else {
                    let _ = write!(out, "\\u{cp:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("16G", 16384)]
    #[case("512M", 512)]
    #[case("1.5G", 1536)]
    #[case("2048K", 2)]
    #[case("8g", 8192)]
    #[case("4GB", 4096)]
    #[case("4 G", 4096)]
    #[case("1024", 1)]
    #[case("0", 1)]
    #[case("1T", 1_048_576)]
    fn mem_values(#[case] input: &str, #[case] expected: u32) {
        assert_eq!(parse_mem_mb(input).unwrap(), expected);
    }

    #[rstest]
    #[case("")]
    #[case("16X")]
    #[case("1.G")]
    #[case("G")]
    #[case("1GBB")]
    #[case("99999999T")]
    fn mem_invalid(#[case] input: &str) {
        let err = parse_mem_mb(input).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "Invalid --mem value: {}  (e.g. 8G, 512M, 2048)",
                py_repr(input)
            )
        );
    }

    #[rstest]
    #[case("02:30:00", 9000)]
    #[case("50:00", 3000)]
    #[case("100:00:00", 360_000)]
    fn walltime_values(#[case] input: &str, #[case] expected: u32) {
        assert_eq!(parse_walltime_sec(input).unwrap(), expected);
    }

    #[rstest]
    #[case("2hours", "Invalid --walltime: '2hours'  (e.g. 02:30:00)")]
    #[case("50", "Invalid --walltime format: '50'")]
    #[case("1:2:3:4", "Invalid --walltime format: '1:2:3:4'")]
    #[case(
        "01:99:00",
        "Invalid --walltime value: '01:99:00'. Minutes and seconds must be 0\u{2013}59."
    )]
    #[case(
        "01:00:99",
        "Invalid --walltime value: '01:00:99'. Minutes and seconds must be 0\u{2013}59."
    )]
    fn walltime_invalid(#[case] input: &str, #[case] message: &str) {
        assert_eq!(parse_walltime_sec(input).unwrap_err().to_string(), message);
    }

    #[rstest]
    #[case("low", 20)]
    #[case("normal", 50)]
    #[case("high", 80)]
    #[case("0", 0)]
    #[case("100", 100)]
    fn priority_values(#[case] input: &str, #[case] expected: u8) {
        assert_eq!(parse_priority(input).unwrap(), expected);
    }

    #[rstest]
    #[case(
        "urgent",
        "--priority must be low/normal/high or 0\u{2013}100, got 'urgent'"
    )]
    #[case("101", "--priority must be 0\u{2013}100, got 101")]
    #[case("-1", "--priority must be 0\u{2013}100, got -1")]
    fn priority_invalid(#[case] input: &str, #[case] message: &str) {
        assert_eq!(parse_priority(input).unwrap_err().to_string(), message);
    }

    #[rstest]
    #[case(None, "\u{2014}")]
    #[case(Some(0), "00:00:00")]
    #[case(Some(9000), "02:30:00")]
    #[case(Some(360_000), "100:00:00")]
    fn walltime_format(#[case] input: Option<u32>, #[case] expected: &str) {
        assert_eq!(format_walltime(input), expected);
    }

    #[rstest]
    #[case(" 4 ", Some(4))]
    #[case("+4", Some(4))]
    #[case("-4", Some(-4))]
    #[case("1_000", Some(1000))]
    #[case("1__0", None)]
    #[case("_1", None)]
    #[case("1_", None)]
    #[case("", None)]
    #[case("-", None)]
    #[case("1.5", None)]
    fn python_int(#[case] input: &str, #[case] expected: Option<i128>) {
        assert_eq!(parse_py_int(input), expected);
    }

    #[rstest]
    #[case("abc", "'abc'")]
    #[case("it's", "\"it's\"")]
    #[case("a\"b'c", "'a\"b\\'c'")]
    #[case("a\\b\n", "'a\\\\b\\n'")]
    #[case("", "''")]
    fn python_repr(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(py_repr(input), expected);
    }
}
