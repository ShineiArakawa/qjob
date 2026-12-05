//! Lenient timestamp parsing for payloads from the Python server.

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde::de::{Deserializer, Error};

/// Deserializes an optional timestamp, reading an offset-less value as UTC.
///
/// # Errors
///
/// Fails when the value is a string that is neither RFC 3339 nor a civil date-time.
pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timestamp>, D::Error> {
    let Some(text) = Option::<String>::deserialize(d)? else {
        return Ok(None);
    };
    if let Ok(ts) = text.parse::<Timestamp>() {
        return Ok(Some(ts));
    }
    let civil: DateTime = text
        .parse()
        .map_err(|_| D::Error::custom("invalid timestamp: expected an RFC 3339 date-time"))?;
    TimeZone::UTC
        .to_timestamp(civil)
        .map(Some)
        .map_err(|_| D::Error::custom("timestamp out of range"))
}
