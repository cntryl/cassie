//! The one spelling in which a typed value is stored and indexed.
//!
//! Index and uniqueness keys are made from this text, so two spellings of one
//! value have to become the same text before either reaches storage.

use std::sync::LazyLock;

use super::extended::temporal::calendar::USECS_PER_DAY;
use super::extended::temporal::session::{DateOrder, IntervalStyle};
use super::extended::temporal::zone::fixed_zone;
use super::extended::temporal::{default_session, TemporalSession};
use super::extended::{ExtendedType, TypeInputError};
use super::typed::TypedValue;
use super::{temporal, DataType, Value};

/// `text` as a column of `data_type` stores it. `None` when `text` is not a
/// value of the type, or the type keeps text as it was given.
///
/// Numbers are not text in storage, so they are left to their own conversion.
#[must_use]
pub fn stored_text(text: &str, data_type: &DataType) -> Option<String> {
    stored_text_in(text, data_type, default_session())
}

/// [`stored_text`] for text that a statement of `session` assigns: its time
/// zone, date order and clock give an incomplete date its meaning.
#[must_use]
pub fn stored_text_in(
    text: &str,
    data_type: &DataType,
    session: &TemporalSession,
) -> Option<String> {
    try_stored_text_in(text, data_type, session)?.ok()
}

/// [`stored_text_in`] with the reason why `session` cannot read `text`. `None`
/// when the type keeps text as it was given.
#[must_use]
pub fn try_stored_text_in(
    text: &str,
    data_type: &DataType,
    session: &TemporalSession,
) -> Option<Result<String, TypeInputError>> {
    let read = |kind: ExtendedType| {
        let value = kind.parse_text_in(text, session);
        value.map(|value| value.text())
    };
    let canonical = |iso: Option<String>, kind, canonical: fn(&str) -> Result<String, String>| {
        iso.map_or_else(
            || read(kind).map(|text| canonical(&text).unwrap_or(text)),
            Ok,
        )
    };
    match data_type.flattened() {
        DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real) => None,
        DataType::Extended(kind) => Some(read(*kind)),
        DataType::Date => Some(canonical(
            temporal::iso_date(text),
            ExtendedType::Date,
            temporal::canonical_date,
        )),
        DataType::Time => Some(canonical(
            temporal::iso_time(text),
            ExtendedType::Time { precision: None },
            temporal::canonical_time,
        )),
        DataType::Timestamp => Some(canonical(
            temporal::iso_timestamp(text),
            ExtendedType::Timestamp { precision: None },
            temporal::canonical_timestamp,
        )),
        _ => None,
    }
}

/// The type of the dates or times that `data_type`, or an array of it, holds as
/// the text that a column stores: a `date`, a `time` or a `timestamp`.
#[must_use]
pub fn stored_time_type(data_type: &DataType) -> Option<ExtendedType> {
    let mut element = data_type.flattened();
    while let DataType::Array(inner) = element {
        element = inner.flattened();
    }
    match element {
        DataType::Date | DataType::Extended(ExtendedType::Date) => Some(ExtendedType::Date),
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => {
            Some(ExtendedType::Time { precision: None })
        }
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
            Some(ExtendedType::Timestamp { precision: None })
        }
        _ => None,
    }
}

/// `value` as an array holds it. Dates and times without a zone are the text a
/// column stores, so arrays compare alike however they were built.
#[must_use]
pub fn stored_element(value: Value) -> Value {
    let text = match &value {
        Value::Typed(date @ TypedValue::Date(_)) => temporal::canonical_date(&date.text()),
        Value::Typed(time @ TypedValue::Time(_)) => temporal::canonical_time(&time.text()),
        Value::Typed(timestamp @ TypedValue::Timestamp(_)) => {
            temporal::canonical_timestamp(&timestamp.text())
        }
        _ => return value,
    };
    text.map_or(value, Value::String)
}

/// [`stored_text`] when every session gives `text` the same meaning. `None`
/// when a time zone, a date order or the clock can change it, as in
/// `2026-01-05 10:00` for a `timestamptz`, `05/02/2026` and `today`.
#[must_use]
pub fn stored_text_in_every_session(text: &str, data_type: &DataType) -> Option<String> {
    let stored = stored_text(text, data_type)?;
    let is_same = |session| stored_text_in(text, data_type, session).as_ref() == Some(&stored);
    (!follows_session(data_type) || other_sessions().iter().all(is_same)).then_some(stored)
}

/// Whether some session reads `text` as a value of the type: `28/02/2026` is a
/// date only where the day comes first.
#[must_use]
pub fn is_value_in_some_session(text: &str, data_type: &DataType) -> bool {
    let reads = |session| stored_text_in(text, data_type, session).is_some();
    stored_text(text, data_type).is_some()
        || (follows_session(data_type) && other_sessions().iter().any(reads))
}

/// Sessions that differ from the default one, and from each other, in all that
/// can change what a text means.
fn other_sessions() -> &'static [TemporalSession; 2] {
    static OTHERS: LazyLock<[TemporalSession; 2]> = LazyLock::new(|| {
        [(5, DateOrder::Dmy), (-7, DateOrder::Ymd)].map(|(east, date_order)| {
            let clock = i64::from(east) * USECS_PER_DAY;
            TemporalSession {
                zone: fixed_zone(east * 3600),
                date_order,
                interval_style: IntervalStyle::SqlStandard,
                transaction_start: clock,
                statement_start: clock,
                ..TemporalSession::default()
            }
        })
    });
    &OTHERS
}

/// Whether the session of a statement can change what a text assigned to
/// `data_type` means.
#[must_use]
pub fn follows_session(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(
                ExtendedType::Date
                    | ExtendedType::Time { .. }
                    | ExtendedType::TimeTz { .. }
                    | ExtendedType::Timestamp { .. }
                    | ExtendedType::TimestampTz { .. }
                    | ExtendedType::Interval { .. }
            )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_give_every_spelling_of_a_value_one_text() {
        // Arrange
        let cases = [
            (
                ExtendedType::TimestampTz { precision: None },
                ["2026-01-05Z", "2026-01-05T02:00:00.000+02"],
                "2026-01-05 00:00:00+00",
            ),
            (
                ExtendedType::TimeTz { precision: None },
                ["09:05Z", "09:05:00.0+00"],
                "09:05:00+00",
            ),
            (
                ExtendedType::Inet,
                ["192.168.0.1/32", "192.168.0.1"],
                "192.168.0.1",
            ),
            (
                ExtendedType::Macaddr,
                ["08-00-2B-01-02-03", "0800.2b01.0203"],
                "08:00:2b:01:02:03",
            ),
            (
                ExtendedType::Interval { typmod: -1 },
                ["1 hour", "60 minutes"],
                "01:00:00",
            ),
        ];

        for (kind, spellings, expected) in cases {
            for spelling in spellings {
                // Act
                let stored = stored_text(spelling, &DataType::Extended(kind));

                // Assert
                assert_eq!(stored.as_deref(), Some(expected), "{spelling}");
            }
        }
    }

    #[test]
    fn should_read_an_incomplete_date_as_the_session_does() {
        // Arrange
        let session = TemporalSession {
            zone: crate::types::extended::temporal::zone::Zone::from_bundled_iana(
                "America/New_York",
            )
            .expect("zone"),
            date_order: DateOrder::Dmy,
            ..TemporalSession::default()
        };
        let zoned = DataType::Extended(ExtendedType::TimestampTz { precision: None });
        let cases = [
            (&zoned, "2026-01-05 10:00", "2026-01-05 15:00:00+00"),
            (&zoned, "05/02/2026 10:00", "2026-02-05 15:00:00+00"),
            (&DataType::Date, "05/02/2026", "2026-02-05"),
            (&DataType::Date, "2026-02-05", "2026-02-05"),
            (
                &DataType::Timestamp,
                "05/02/2026 10:00",
                "2026-02-05T10:00:00.000000Z",
            ),
        ];

        for (data_type, text, expected) in cases {
            // Act
            let stored = stored_text_in(text, data_type, &session);

            // Assert
            assert_eq!(stored.as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn should_tell_which_texts_every_session_reads_alike() {
        // Arrange
        let zoned = DataType::Extended(ExtendedType::TimestampTz { precision: None });
        let interval = DataType::Extended(ExtendedType::Interval { typmod: -1 });
        let cases = [
            (&zoned, "2026-01-05Z", Some("2026-01-05 00:00:00+00")),
            (&zoned, "2026-01-05 10:00", None),
            (&zoned, "05/02/2026 10:00Z", None),
            (&zoned, "now", None),
            (&DataType::Date, "20260105", Some("2026-01-05")),
            (&DataType::Date, "January 8, 1999", Some("1999-01-08")),
            (&DataType::Date, "05/02/2026", None),
            (&DataType::Date, "today", None),
            (
                &DataType::Timestamp,
                "2026-01-05 10:00",
                Some("2026-01-05T10:00:00.000000Z"),
            ),
            (&interval, "24 hours", Some("24:00:00")),
            (&interval, "-1 2:03:04", None),
        ];

        for (data_type, text, expected) in cases {
            // Act
            let stored = stored_text_in_every_session(text, data_type);

            // Assert
            assert_eq!(stored.as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn should_know_a_date_that_only_some_sessions_read() {
        // Arrange
        let cases = [
            ("28/02/2026", true),
            ("2026-02-05", true),
            ("40/40/2026", false),
        ];

        for (text, expected) in cases {
            // Act
            let is_date = is_value_in_some_session(text, &DataType::Date);

            // Assert
            assert_eq!(is_date, expected, "{text}");
        }
    }

    #[test]
    fn should_leave_text_that_is_not_a_value_of_the_type() {
        // Arrange
        let cases = [
            (DataType::Date, "garbage"),
            (DataType::Text, "2026-01-05Z"),
            (DataType::Extended(ExtendedType::Inet), "300.0.0.1"),
        ];

        for (data_type, text) in cases {
            // Act
            let stored = stored_text(text, &data_type);

            // Assert
            assert_eq!(stored, None, "{text}");
        }
    }
}
