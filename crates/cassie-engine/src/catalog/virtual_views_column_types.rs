//! How `information_schema.columns` describes the type of a column. Names are
//! those of the SQL standard, without a length or a precision.
use crate::types::extended::ExtendedType;
use crate::types::DataType;

/// Digits of a second that a temporal type without a precision keeps.
const DEFAULT_FRACTION_DIGITS: i64 = 6;

pub(super) fn character_length(data_type: &DataType) -> Option<i64> {
    match data_type {
        DataType::Char { length } => Some(i64::from(length.unwrap_or(1))),
        DataType::Varchar { length }
        | DataType::Extended(ExtendedType::Bit { length } | ExtendedType::VarBit { length }) => {
            length.map(i64::from)
        }
        _ => None,
    }
}

pub(super) fn numeric_precision(data_type: &DataType) -> Option<i64> {
    match data_type {
        DataType::SmallInt => Some(16),
        DataType::Int => Some(32),
        DataType::BigInt => Some(64),
        DataType::Float => Some(53),
        DataType::Extended(ExtendedType::Real) => Some(24),
        DataType::Extended(ExtendedType::Numeric(Some(declared))) => {
            Some(i64::from(declared.precision))
        }
        _ => None,
    }
}

pub(super) fn numeric_scale(data_type: &DataType) -> Option<i64> {
    match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => Some(0),
        DataType::Extended(ExtendedType::Numeric(Some(declared))) => {
            Some(i64::from(declared.scale))
        }
        _ => None,
    }
}

pub(super) fn datetime_precision(data_type: &DataType) -> Option<i64> {
    match data_type {
        DataType::Date | DataType::Extended(ExtendedType::Date) => Some(0),
        DataType::Time | DataType::Timestamp => Some(DEFAULT_FRACTION_DIGITS),
        DataType::Extended(
            ExtendedType::Time { precision }
            | ExtendedType::TimeTz { precision }
            | ExtendedType::Timestamp { precision }
            | ExtendedType::TimestampTz { precision },
        ) => Some(precision.map_or(DEFAULT_FRACTION_DIGITS, i64::from)),
        DataType::Extended(ExtendedType::Interval { typmod }) => {
            // The low half holds the precision, all ones for none.
            Some(match typmod & 0xFFFF {
                0xFFFF => DEFAULT_FRACTION_DIGITS,
                digits => i64::from(digits),
            })
        }
        _ => None,
    }
}

pub(super) fn standard_name(data_type: &DataType) -> String {
    match data_type {
        DataType::Null => "null",
        DataType::SmallInt => "smallint",
        DataType::Int => "integer",
        DataType::BigInt => "bigint",
        DataType::Float => "double precision",
        DataType::Boolean => "boolean",
        DataType::Name => "name",
        DataType::Text => "text",
        DataType::Char { .. } => "character",
        DataType::Varchar { .. } => "character varying",
        DataType::Bytea => "bytea",
        DataType::Uuid => "uuid",
        DataType::Date => "date",
        DataType::Time => "time without time zone",
        DataType::Timestamp => "timestamp without time zone",
        DataType::Vector(Some(dimensions)) => return format!("vector({dimensions})"),
        DataType::Vector(None) => "vector",
        DataType::Json => "json",
        DataType::Jsonb => "jsonb",
        DataType::JsonPath => "jsonpath",
        DataType::Array(_) => "ARRAY",
        DataType::Composite(_) | DataType::Enum(_) => "USER-DEFINED",
        DataType::Domain(descriptor) => return standard_name(&descriptor.base),
        DataType::ObjectId(kind) => kind.name(),
        DataType::Extended(ExtendedType::Time { .. }) => "time without time zone",
        DataType::Extended(ExtendedType::Timestamp { .. }) => "timestamp without time zone",
        DataType::Extended(kind) => kind.name(),
    }
    .to_owned()
}
