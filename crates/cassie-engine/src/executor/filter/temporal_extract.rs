//! `EXTRACT`: the `numeric` form of `date_part` with PostgreSQL's scales.
use super::QueryError;
use crate::executor::filter::temporal::type_error;
use crate::types::extended::numeric::{pow10, Numeric};
use crate::types::extended::temporal::calendar::{
    date2j, is_valid_date, iso_week, iso_year, j2date, j2day, timestamp_to_fields, DAYS_PER_MONTH,
    MONTHS_PER_YEAR, POSTGRES_EPOCH_JDATE, SECS_PER_DAY, TIMESTAMP_END_JULIAN, UNIX_EPOCH_JDATE,
    UNIX_TO_POSTGRES_SECS, USECS_PER_DAY, USECS_PER_SEC,
};
use crate::types::extended::temporal::tokens::{
    date_keyword, field_unit, unit_keyword, Keyword, Reserved, Unit,
};
use crate::types::typed::TypedValue;
use crate::types::Value;

fn unsupported(unit: &str, type_name: &str) -> QueryError {
    type_error(crate::types::extended::TypeInputError::new(
        "0A000",
        format!("unit \"{unit}\" not supported for type {type_name}"),
    ))
}

fn scaled(mantissa: i128, scale: u32) -> Numeric {
    Numeric::finite(num_bigint::BigInt::from(mantissa), scale)
}

pub(super) fn validate_date_unit(unit_name: &str, source: &TypedValue) -> Result<(), QueryError> {
    if !matches!(source, TypedValue::Date(_)) {
        return Ok(());
    }
    let mut end = unit_name.len().min(63);
    while !unit_name.is_char_boundary(end) {
        end -= 1;
    }
    let lower = unit_name[..end].to_ascii_lowercase();
    match unit_keyword(&lower).or_else(|| date_keyword(&lower)) {
        Some(
            Keyword::Units(
                Unit::Hour
                | Unit::Minute
                | Unit::Second
                | Unit::Millisecond
                | Unit::Microsecond
                | Unit::Timezone
                | Unit::TimezoneHour
                | Unit::TimezoneMinute,
            )
            | Keyword::Reserved(
                Reserved::Late
                | Reserved::Early
                | Reserved::Now
                | Reserved::Today
                | Reserved::Tomorrow
                | Reserved::Yesterday
                | Reserved::Zulu,
            ),
        ) => Err(unsupported(&lower, "date")),
        Some(Keyword::Units(_) | Keyword::Reserved(Reserved::Epoch)) => Ok(()),
        _ => Err(type_error(crate::types::extended::TypeInputError::new(
            "22023",
            format!("unit \"{lower}\" not recognized for type date"),
        ))),
    }
}

/// Extracts supported fields from finite DATE values beyond timestamp's range.
pub(super) fn wide_date_part(unit_name: &str, source: &TypedValue) -> Option<Value> {
    let TypedValue::Date(date) = source else {
        return None;
    };
    let date = i64::from(*date);
    if !is_valid_date(date) || date < TIMESTAMP_END_JULIAN - i64::from(POSTGRES_EPOCH_JDATE) {
        return None;
    }
    let unit = field_unit(unit_name)?;
    let julian = date + i64::from(POSTGRES_EPOCH_JDATE);
    let (year, month, day) = j2date(julian);
    let year_i64 = i64::from(year);
    let result = match unit {
        Unit::Day => i64::from(day),
        Unit::Month => i64::from(month),
        Unit::Quarter => i64::from((month - 1) / 3 + 1),
        Unit::Week => i64::from(iso_week(year, month, day)),
        Unit::Year => year_i64,
        Unit::Decade => year_i64 / 10,
        Unit::Century => (year_i64 + 99) / 100,
        Unit::Millennium => (year_i64 + 999) / 1000,
        Unit::Julian => julian,
        Unit::IsoYear => i64::from(iso_year(year, month, day)),
        Unit::Dow => i64::from(j2day(julian)),
        Unit::IsoDow => i64::from(match j2day(julian) {
            0 => 7,
            day => day,
        }),
        Unit::Doy => julian - date2j(year, 1, 1) + 1,
        Unit::Epoch => (julian - i64::from(UNIX_EPOCH_JDATE)) * SECS_PER_DAY,
        _ => return None,
    };
    Some(Value::Typed(TypedValue::Numeric(Numeric::from_i64(result))))
}

/// Converts a `date_part` result to `EXTRACT`'s exact `numeric`.
///
/// `source` is the original argument (before `date` was widened), `part`
/// the `date_part` value.
pub(super) fn numeric_part(
    unit_name: &str,
    source: &TypedValue,
    part: f64,
) -> Result<Value, QueryError> {
    let unit = field_unit(unit_name);
    if part.is_infinite() {
        return Ok(Value::Typed(TypedValue::Numeric(if part > 0.0 {
            Numeric::Infinity
        } else {
            Numeric::NegInfinity
        })));
    }
    let numeric = match (unit, source) {
        (Some(Unit::Epoch), TypedValue::Timestamp(value) | TypedValue::TimestampTz(value)) => {
            let micros =
                i128::from(*value) + i128::from(UNIX_TO_POSTGRES_SECS) * i128::from(USECS_PER_SEC);
            // Above PostgreSQL's i64 boundary, numeric division first rounds
            // the positive result to four decimal places, then pads to six.
            let rounded = if micros >= i128::from(i64::MAX) {
                (micros + 50) / 100 * 100
            } else {
                micros
            };
            scaled(rounded, 6)
        }
        (Some(Unit::Epoch), TypedValue::Time(value)) => scaled(i128::from(*value), 6),
        (Some(Unit::Epoch), TypedValue::TimeTz(value)) => scaled(
            i128::from(value.time) + i128::from(value.zone) * i128::from(USECS_PER_SEC),
            6,
        ),
        (Some(Unit::Epoch), TypedValue::Interval(value)) => {
            // PostgreSQL's interval epoch uses 365.25-day years and 30-day
            // remaining months. Integer microseconds retain EXTRACT's precision.
            let years = i128::from(value.months / MONTHS_PER_YEAR);
            let months = i128::from(value.months % MONTHS_PER_YEAR);
            let days = i128::from(value.days) + months * i128::from(DAYS_PER_MONTH);
            scaled(
                i128::from(value.micros)
                    + days * i128::from(USECS_PER_DAY)
                    + years * 1461 * i128::from(USECS_PER_DAY) / 4,
                6,
            )
        }
        (Some(Unit::Julian), TypedValue::Timestamp(value)) => julian(*value)?,
        (Some(Unit::Second | Unit::Epoch), _) if !matches!(source, TypedValue::Date(_)) => {
            from_f64(part, 6)
        }
        (Some(Unit::Millisecond), _) => from_f64(part, 3),
        _ => from_f64(part, 0),
    };
    Ok(Value::Typed(TypedValue::Numeric(numeric)))
}

fn from_f64(value: f64, scale: u32) -> Numeric {
    let factor = num_traits::ToPrimitive::to_f64(&pow10(scale)).unwrap_or(1.0);
    let mantissa = (value * factor).round();
    scaled(
        num_traits::ToPrimitive::to_i128(&mantissa).unwrap_or(0),
        scale,
    )
}

/// The Julian day with its fractional day, divided exactly as `numeric`.
fn julian(local: i64) -> Result<Numeric, QueryError> {
    let fields = timestamp_to_fields(local).ok_or_else(|| {
        type_error(crate::types::extended::temporal::range_error(
            "timestamp out of range",
        ))
    })?;
    let day = date2j(fields.year, fields.month, fields.day);
    let micros = i128::from(local.rem_euclid(USECS_PER_DAY));
    let total = num_bigint::BigInt::from(i128::from(day) * i128::from(USECS_PER_DAY) + micros);
    // PostgreSQL divides the time of day by the length of a day to 16 digits,
    // and to four more for each group of four digits that the time is shorter.
    // It rounds half away from zero.
    let scale = match micros {
        0..=9_999 => 28,
        10_000..=99_999_999 => 24,
        _ => 20,
    };
    let divisor = num_bigint::BigInt::from(USECS_PER_DAY);
    let scaled_total = total * pow10(scale) * 2 + &divisor;
    let mantissa = scaled_total / (divisor * 2);
    Ok(Numeric::finite(mantissa, scale))
}
