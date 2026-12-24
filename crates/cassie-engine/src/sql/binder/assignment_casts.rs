//! The types between which PostgreSQL casts on assignment.

use std::mem::discriminant;

use crate::types::extended::ExtendedType;
use crate::types::DataType;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Integer,
    Numeric,
    ObjectId,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    Interval,
    Json,
    Bits,
    Network,
    MacAddress,
}

pub(crate) fn family(data_type: &DataType) -> Option<Family> {
    Some(match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => Family::Integer,
        DataType::Float | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_)) => {
            Family::Numeric
        }
        DataType::ObjectId(_) => Family::ObjectId,
        DataType::Date | DataType::Extended(ExtendedType::Date) => Family::Date,
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => Family::Time,
        DataType::Extended(ExtendedType::TimeTz { .. }) => Family::TimeTz,
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
            Family::Timestamp
        }
        DataType::Extended(ExtendedType::TimestampTz { .. }) => Family::TimestampTz,
        DataType::Extended(ExtendedType::Interval { .. }) => Family::Interval,
        DataType::Json | DataType::Jsonb => Family::Json,
        DataType::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }) => Family::Bits,
        DataType::Extended(ExtendedType::Inet | ExtendedType::Cidr) => Family::Network,
        DataType::Extended(ExtendedType::Macaddr | ExtendedType::Macaddr8) => Family::MacAddress,
        _ => return None,
    })
}

/// Whether a `source` value can be assigned to a `target` column without an
/// explicit cast. Anything can be assigned to a character column.
pub(crate) fn assignable(source: &DataType, target: &DataType) -> bool {
    let (source, target) = (source.flattened(), target.flattened());
    if source == target
        || matches!(
            target,
            DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
        )
    {
        return true;
    }
    if let (DataType::Array(source), DataType::Array(target)) = (source, target) {
        return assignable(source, target);
    }
    match (family(source), family(target)) {
        // An object identifier has no cast to smallint.
        (Some(Family::ObjectId), Some(Family::Integer)) => *target != DataType::SmallInt,
        (Some(source), Some(target)) => {
            source == target
                || matches!(
                    (source, target),
                    (Family::Integer, Family::Numeric | Family::ObjectId)
                        | (Family::Numeric, Family::Integer)
                        | (Family::Date, Family::Timestamp | Family::TimestampTz)
                        | (
                            Family::Timestamp,
                            Family::Date | Family::Time | Family::TimestampTz
                        )
                        | (
                            Family::TimestampTz,
                            Family::Date | Family::Time | Family::TimeTz | Family::Timestamp
                        )
                        | (Family::Time, Family::TimeTz | Family::Interval)
                        | (Family::TimeTz | Family::Interval, Family::Time)
                )
        }
        (None, None) => discriminant(source) == discriminant(target),
        _ => false,
    }
}
