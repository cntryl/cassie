//! Retention duration and timestamp arithmetic shared by policy enforcement.

use cassie_core::types::temporal::parse_timestamp_utc;
use time::OffsetDateTime;

/// Parses a retention duration of the form `<positive number> <unit>`.
///
/// # Errors
///
/// Returns the user-facing message when the duration is empty, malformed,
/// non-positive, uses an unsupported unit, or overflows the supported range.
pub fn parse_duration(raw: &str) -> Result<time::Duration, String> {
    let mut parts = raw.split_whitespace();
    let amount = parts
        .next()
        .ok_or_else(|| "retention duration cannot be empty".to_string())?
        .parse::<i64>()
        .map_err(|_| "retention duration requires a number".to_string())?;
    let unit = parts
        .next()
        .ok_or_else(|| "retention duration requires a unit".to_string())?;
    if amount <= 0 || parts.next().is_some() {
        return Err("retention duration must be '<positive number> <unit>'".into());
    }
    let seconds_per_unit = match unit.to_ascii_lowercase().as_str() {
        "minute" | "minutes" => 60,
        "hour" | "hours" => 3_600,
        "day" | "days" => 86_400,
        _ => {
            return Err("retention duration supports minutes, hours, or days".into());
        }
    };
    let seconds = amount
        .checked_mul(seconds_per_unit)
        .ok_or_else(|| "retention duration exceeds the supported range".to_string())?;
    Ok(time::Duration::seconds(seconds))
}

/// Returns the instant before `enforce_at` that bounds rows eligible for deletion.
///
/// # Errors
///
/// Returns an error when the duration is invalid or the boundary leaves the
/// supported timestamp range.
pub fn delete_before(enforce_at: OffsetDateTime, raw: &str) -> Result<OffsetDateTime, String> {
    enforce_at
        .checked_sub(parse_duration(raw)?)
        .ok_or_else(|| "retention deletion boundary exceeds the supported timestamp range".into())
}

/// Parses an RFC 3339 retention timestamp.
///
/// # Errors
///
/// Returns a message when the input is not RFC 3339.
pub fn parse_timestamp(raw: &str) -> Result<OffsetDateTime, String> {
    parse_timestamp_utc(raw).map_err(|_| "retention timestamp must be RFC3339".to_string())
}

/// Converts a timestamp to whole Unix milliseconds, saturating to zero before the epoch.
#[must_use]
pub fn millis(timestamp: OffsetDateTime) -> u64 {
    u64::try_from(timestamp.unix_timestamp_nanos()).map_or_default(|nanos| nanos / 1_000_000)
}

/// Converts a timestamp to UTC microseconds.
///
/// # Errors
///
/// Returns a message when the value does not fit in `i64` microseconds.
pub fn micros(timestamp: OffsetDateTime) -> Result<i64, String> {
    i64::try_from(timestamp.unix_timestamp_nanos() / 1_000)
        .map_err(|_| "retention timestamp exceeds UTC microseconds".into())
}

/// Converts UTC microseconds back to a timestamp.
///
/// # Errors
///
/// Returns the time library's range error when the value is out of range.
pub fn from_micros(value: i64) -> Result<OffsetDateTime, String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(value) * 1_000)
        .map_err(|error| error.to_string())
}
