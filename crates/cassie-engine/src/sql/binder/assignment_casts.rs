//! The types between which PostgreSQL casts on assignment.

use std::mem::discriminant;

use crate::types::extended::ExtendedType;
use crate::types::DataType;
use crate::sql::ast::{CastIdentity, Expr};
use super::coalesce_results::ResultTypes;
use cassie_runtime::DiagnosticError;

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

/// `data_type` without its lengths, at any depth. An explicit cast cuts or pads
/// a value to a length, which an assignment refuses; the column checks it.
pub(crate) fn without_lengths(data_type: &DataType) -> DataType {
    match data_type {
        DataType::Char { .. } | DataType::Varchar { .. } => DataType::Text,
        DataType::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }) => {
            DataType::Extended(ExtendedType::VarBit { length: None })
        }
        DataType::Array(element) => DataType::Array(Box::new(without_lengths(element))),
        other => other.clone(),
    }
}

/// Whether the type, or its elements, bound the length, precision or scale of a
/// value.
pub(crate) fn has_modifier(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Array(element) => has_modifier(element),
        DataType::Char { .. } => true,
        DataType::Varchar { length } => length.is_some(),
        DataType::Extended(kind) => kind.typmod() >= 0,
        _ => false,
    }
}

/// Cast a value to the assignment target before execution. Assignment
/// identity keeps character-length and array-element rules distinct from an
/// explicit SQL cast.
pub(crate) fn assignment(
    expression: &mut Expr,
    types: &ResultTypes,
    target: &DataType,
) {
    let source = types.expression_type(expression);
    if matches!(target, DataType::Array(_)) {
        let needs_cast = source.as_ref().is_some_and(|source| {
            matches!(source, DataType::Array(_)) && assignable(source, target)
        });
        if needs_cast {
            cast_assignment(expression, target, source);
        }
        return;
    }
    if character_type(target) {
        let needs_cast = source
            .as_ref()
            .is_some_and(|source| source != target && assignable(source, target))
            || matches!(expression, Expr::StringLiteral(_));
        if needs_cast {
            cast_assignment(expression, target, source);
        }
        return;
    }
    if matches!(target, DataType::ObjectId(crate::types::ObjectIdKind::Oid)) {
        let needs_cast = matches!(expression, Expr::StringLiteral(_))
            || source.as_ref().is_some_and(|source| {
                matches!(
                    source,
                    DataType::SmallInt | DataType::Int | DataType::BigInt
                )
            });
        if needs_cast {
            cast_assignment(expression, target, source);
        }
    }
}

fn cast_assignment(expression: &mut Expr, target: &DataType, source: Option<DataType>) {
    if matches!(expression, Expr::Cast { data_type, .. } if data_type == target) {
        return;
    }
    let original = std::mem::replace(expression, Expr::Null);
    *expression = Expr::Cast {
        expr: Box::new(original),
        data_type: target.clone(),
        source_type: source,
        identity: CastIdentity::Assignment,
    };
}

/// Whether `data_type` is an array of character elements.
pub(crate) fn character_array(data_type: &DataType) -> bool {
    matches!(data_type.flattened(), DataType::Array(element) if character_type(element))
}

/// Whether `data_type` is an array of timestamps without a time zone. Its
/// elements are the text a column stores, which names UTC, so a conversion has
/// to know that they are timestamps.
pub(crate) fn timestamp_array(data_type: &DataType) -> bool {
    matches!(data_type.flattened(), DataType::Array(element) if matches!(
        element.flattened(),
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. })
    ))
}

/// Whether the type, or the domain's base, holds characters.
pub(crate) fn character_type(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    )
}

/// Whether a foreign key of type `referencing` can compare with a key of type
/// `referenced`: PostgreSQL needs an equality operator of the key's family, at
/// most after an implicit cast of the referencing value.
pub(crate) fn foreign_key_comparable(referencing: &DataType, referenced: &DataType) -> bool {
    use Family::{Date, Integer, Interval, Numeric, Time, TimeTz, Timestamp, TimestampTz};
    let (from, to) = (referencing.flattened(), referenced.flattened());
    if from == to || (character_type(from) && character_type(to)) {
        return true;
    }
    if let (DataType::Array(from), DataType::Array(to)) = (from, to) {
        return discriminant(from.flattened()) == discriminant(to.flattened());
    }
    // A column keeps the descriptor of its enum as it was when declared.
    if let (DataType::Enum(from), DataType::Enum(to)) = (from, to) {
        return from.oid == to.oid;
    }
    let float = |data_type: &DataType| {
        matches!(
            data_type,
            DataType::Float | DataType::Extended(ExtendedType::Real)
        )
    };
    match (family(from), family(to)) {
        (Some(Integer), Some(Numeric | Family::ObjectId))
        | (Some(Date | Timestamp | TimestampTz), Some(Date | Timestamp | TimestampTz))
        | (Some(Time), Some(TimeTz | Interval)) => true,
        // A float has no implicit cast to numeric.
        (Some(Numeric), Some(Numeric)) => float(to) || !float(from),
        (Some(Family::MacAddress), Some(Family::MacAddress)) => {
            matches!(to, DataType::Extended(ExtendedType::Macaddr8))
        }
        (Some(left), Some(right)) => left == right,
        (None, None) => discriminant(from) == discriminant(to),
        _ => false,
    }
}

/// The refusal of a foreign key that `foreign_key_comparable` does not allow,
/// between the column and the referenced column with their types.
pub(crate) fn incomparable_foreign_key(
    name: &str,
    (column, referencing): (&str, &DataType),
    (key, referenced): (&str, &DataType),
) -> DiagnosticError {
    let type_name = |data_type: &DataType| match data_type {
        DataType::Char { .. } => "character".to_owned(),
        DataType::Varchar { .. } => "character varying".to_owned(),
        DataType::Time => "time without time zone".to_owned(),
        DataType::Timestamp => "timestamp without time zone".to_owned(),
        other => super::values::pg_name(other),
    };
    DiagnosticError::new(
        "42804",
        format!("foreign key constraint \"{name}\" cannot be implemented"),
    )
    .with_detail(format!(
        "Key columns \"{column}\" of the referencing table and \"{key}\" of the referenced table \
         are of incompatible types: {} and {}.",
        type_name(referencing),
        type_name(referenced)
    ))
}
