//! Preserve declared ARRAY and CHAR semantics through a projection without
//! changing values, aliases or equality keys.
use std::collections::HashMap;
use std::sync::Arc;

use crate::catalog::FunctionMeta;
use crate::types::DataType;

use super::array_order;
use super::batch::RowAccess;
use super::projection::ProjectionOp;

pub(super) fn projected<R: RowAccess>(
    row: &R,
    ops: &[ProjectionOp],
    functions: &HashMap<String, FunctionMeta>,
) -> Option<Arc<Vec<DataType>>> {
    if !required(row)
        && !ops.iter().any(|op| match op {
            ProjectionOp::ScalarFunction { .. } => true,
            ProjectionOp::Column { source, .. } | ProjectionOp::WindowFunction { source, .. } => {
                row.column_type(source).is_some_and(required_type)
            }
            ProjectionOp::AggregateFunction { lookups, .. } => lookups
                .iter()
                .any(|name| row.column_type(name).is_some_and(required_type)),
            ProjectionOp::Wildcard => false,
        })
    {
        return None;
    }
    let mut types = Vec::new();
    for op in ops {
        match op {
            ProjectionOp::Wildcard => {
                types.extend(
                    row.entries()
                        .iter()
                        .enumerate()
                        .filter(|(index, (name, _))| {
                            !name.starts_with('\0')
                                && !super::projection::is_window_value_key(name)
                                && !super::projection::hidden_wildcard_entry(*index, name)
                        })
                        .map(|(index, _)| row.entry_type(index).cloned().unwrap_or(DataType::Null)),
                );
            }
            ProjectionOp::Column { source, .. } | ProjectionOp::WindowFunction { source, .. } => {
                types.push(row.column_type(source).cloned().unwrap_or(DataType::Null));
            }
            ProjectionOp::AggregateFunction { lookups, .. } => types.push(
                lookups
                    .iter()
                    .find_map(|name| row.column_type(name))
                    .cloned()
                    .unwrap_or(DataType::Null),
            ),
            ProjectionOp::ScalarFunction {
                expr,
                precomputed_key,
                ..
            } => types.push(
                precomputed_key
                    .as_ref()
                    .and_then(|name| row.column_type(name))
                    .cloned()
                    .or_else(|| array_order::expression_type(row, expr, functions))
                    .unwrap_or(DataType::Null),
            ),
        }
    }
    types
        .iter()
        .any(cassie_core::types::DataType::travels_with_rows)
        .then(|| types.into())
}

pub(super) fn required(row: &impl RowAccess) -> bool {
    row.has_array_types()
        || (0..row.entries().len()).any(|index| {
            row.entry_type(index)
                .is_some_and(DataType::travels_with_rows)
        })
}

pub(super) fn required_type(data_type: &DataType) -> bool {
    data_type.travels_with_rows()
}

#[cfg(test)]
mod tests {
    use super::projected;
    use crate::executor::batch::BatchRow;
    use crate::executor::projection::ProjectionOp;
    use crate::types::{DataType, Value};

    #[test]
    fn should_match_wildcard_types_to_visible_values_after_hiding_identity() {
        // Arrange
        let mut row = BatchRow::new(vec![
            ("_id".into(), Value::String("row-1".to_owned())),
            (
                "items".into(),
                Value::Array(
                    crate::types::SqlArray::from_elements(vec![Value::Int64(1)])
                        .expect("native array"),
                ),
            ),
            ("_id".into(), Value::String("visible".to_owned())),
        ]);
        row.set_data_types(
            vec![
                DataType::Text,
                DataType::Array(Box::new(DataType::Int)),
                DataType::Text,
            ]
            .into(),
        );
        let ops = vec![ProjectionOp::Wildcard];
        assert!(matches!(ops.as_slice(), [ProjectionOp::Wildcard]));

        // Act
        let types =
            projected(&row, &ops, &std::collections::HashMap::default()).expect("wildcard types");

        // Assert
        assert_eq!(
            types.as_ref(),
            &[DataType::Array(Box::new(DataType::Int)), DataType::Text]
        );
    }
}
