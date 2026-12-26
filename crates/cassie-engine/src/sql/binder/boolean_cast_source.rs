//! Source identities for selected explicit CAST families.
use super::{Catalog, DataType, Expr, ResultTypes};
use crate::sql::binder::assignment_casts;

/// The recorded source of a timestamp array, whatever its precision.
fn timestamps() -> DataType {
    DataType::Array(Box::new(DataType::Timestamp))
}

pub(super) fn cast_source_type(
    expr: &Expr,
    target: &DataType,
    types: &ResultTypes,
    catalog: &Catalog,
) -> Option<DataType> {
    if target.is_json() {
        return types.expression_type(expr).filter(DataType::is_json);
    }
    if let DataType::Array(element) = target {
        let source = types
            .expression_type(expr)
            .filter(|source| matches!(source, DataType::Array(_)))?;
        if source == *target || crate::executor::filter::temporal::arrays::converts(&source, target)
        {
            return Some(source);
        }
        // Every other conversion of a timestamp array reads its elements by type.
        if assignment_casts::timestamp_array(&source) {
            return Some(timestamps());
        }
        return matches!(
            element.as_ref(),
            DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
        )
        .then_some(source);
    }
    if *target == DataType::Date {
        return types
            .expression_type(expr)
            .filter(|source| *source == DataType::Timestamp);
    }
    if *target == DataType::Uuid {
        return types
            .expression_type(expr)
            .filter(|source| *source == DataType::Bytea);
    }
    if let Some(DataType::Jsonb) = types.expression_type(expr) {
        return Some(DataType::Jsonb);
    }
    if *target == DataType::Bytea || crate::types::IntegerWidth::from_data_type(target).is_some() {
        return types.expression_type(expr).filter(|source| {
            (*target == DataType::Bytea
                && (*source == DataType::Uuid
                    || crate::types::IntegerWidth::from_data_type(source).is_some()))
                || (*source == DataType::Bytea
                    && crate::types::IntegerWidth::from_data_type(target).is_some())
        });
    }
    if !matches!(
        target,
        DataType::Text | DataType::Name | DataType::Varchar { .. } | DataType::Char { .. }
    ) {
        return None;
    }
    if let Some(source @ DataType::Array(_)) = types.expression_type(expr) {
        return Some(if assignment_casts::timestamp_array(&source) {
            timestamps()
        } else {
            source
        });
    }
    // These selected output conversions need source identity. Unresolved
    // NUMERIC carriers must not be relabeled as proven FLOAT8, and no heap
    // type descriptor is cloned just to annotate an unrelated cast.
    types.expression_type(expr).filter(|kind| {
        matches!(
            kind,
            DataType::Time
                | DataType::Timestamp
                | DataType::Char { .. }
                | DataType::ObjectId(_)
                | DataType::Jsonb
        ) || (*kind == DataType::Float && types.proven_float8(expr, catalog))
    })
}
