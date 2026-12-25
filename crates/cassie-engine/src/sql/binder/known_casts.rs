//! The casts between built-in types that PostgreSQL has (`pg_cast`).
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_runtime::{CassieError, DiagnosticError};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    Fraction,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    Interval,
    Json,
    Jsonb,
    Uuid,
    Bytea,
}

/// `None` for strings, which convert to and from every type, and for the types
/// whose casts are decided elsewhere.
const fn kind(data_type: &DataType) -> Option<Kind> {
    Some(match data_type {
        DataType::Boolean => Kind::Boolean,
        DataType::SmallInt => Kind::SmallInt,
        DataType::Int => Kind::Integer,
        DataType::BigInt => Kind::BigInt,
        DataType::Float | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_)) => {
            Kind::Fraction
        }
        DataType::Date | DataType::Extended(ExtendedType::Date) => Kind::Date,
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => Kind::Time,
        DataType::Extended(ExtendedType::TimeTz { .. }) => Kind::TimeTz,
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => Kind::Timestamp,
        DataType::Extended(ExtendedType::TimestampTz { .. }) => Kind::TimestampTz,
        DataType::Extended(ExtendedType::Interval { .. }) => Kind::Interval,
        DataType::Json => Kind::Json,
        DataType::Jsonb => Kind::Jsonb,
        DataType::Uuid => Kind::Uuid,
        DataType::Bytea => Kind::Bytea,
        _ => return None,
    })
}

const fn exists(source: Kind, target: Kind) -> bool {
    use Kind::{
        BigInt, Boolean, Bytea, Date, Fraction, Integer, Interval, Json, Jsonb, SmallInt, Time,
        TimeTz, Timestamp, TimestampTz,
    };
    match source {
        Boolean => matches!(target, Integer),
        SmallInt => matches!(target, Integer | BigInt | Fraction | Bytea),
        Integer => matches!(target, Boolean | SmallInt | BigInt | Fraction | Bytea),
        BigInt => matches!(target, SmallInt | Integer | Fraction | Bytea),
        Bytea => matches!(target, SmallInt | Integer | BigInt),
        Fraction => matches!(target, SmallInt | Integer | BigInt | Fraction),
        Date => matches!(target, Timestamp | TimestampTz),
        Time => matches!(target, Interval | TimeTz),
        TimeTz | Interval => matches!(target, Time),
        Timestamp => matches!(target, Date | Time | TimestampTz),
        TimestampTz => matches!(target, Date | Time | Timestamp | TimeTz),
        Json => matches!(target, Jsonb),
        Jsonb => matches!(
            target,
            Boolean | SmallInt | Integer | BigInt | Fraction | Json
        ),
        Kind::Uuid => false,
    }
}

/// Checks the cast of a value of the type `source` to `target`.
///
/// # Errors
/// Returns `42846` when both are built-in types without such a cast.
pub(super) fn require(source: Option<&DataType>, target: &DataType) -> Result<(), CassieError> {
    let Some(source) = source else {
        return Ok(());
    };
    let known = match (source, target) {
        (DataType::Array(from), DataType::Array(to)) => pair(from, to),
        (DataType::Array(_), to) => kind(to).is_none() || matches!(target, DataType::Bytea),
        (from, DataType::Array(_)) => kind(from).is_none(),
        (from, to) => pair(from, to),
    };
    if known {
        return Ok(());
    }
    let name = super::super::values::pg_name;
    Err(DiagnosticError::new(
        "42846",
        format!("cannot cast type {} to {}", name(source), name(target)),
    )
    .into())
}

fn pair(source: &DataType, target: &DataType) -> bool {
    match (kind(source), kind(target)) {
        (Some(source), Some(target)) => source == target || exists(source, target),
        _ => true,
    }
}
