//! Assemble the surviving pages of one star dimension in logical row order.
use super::{check_lane_controls, invalid, Cell, Column, QueryError, TypedBatch};
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use std::mem::size_of;

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static MATERIALIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_materialized() -> usize {
    MATERIALIZED.with(std::cell::Cell::take)
}

impl TypedBatch {
    pub(crate) fn concat_dimension(
        controls: &QueryExecutionControls,
        schema: &[(ColumnName, DataType)],
        parts: &[Self],
    ) -> Result<Self, QueryError> {
        let rows = parts
            .iter()
            .try_fold(0, |count, part| add(count, part.len()))?;
        if parts.is_empty()
            || !schema.iter().all(|(_, data_type)| {
                matches!(
                    data_type,
                    DataType::SmallInt
                        | DataType::Int
                        | DataType::BigInt
                        | DataType::Date
                        | DataType::Text
                )
            })
        {
            return Self::concat_values(controls, schema, parts, rows);
        }
        let _memory = controls.reserve_query_memory(mul(schema.len(), size_of::<Column>())?)?;
        let mut columns = Vec::with_capacity(schema.len());
        for (name, data_type) in schema {
            let _scratch = controls.reserve_query_memory(mul(rows, size_of::<Cell<'_>>())?)?;
            let mut cells = Vec::with_capacity(rows);
            for part in parts {
                let index = part.column_index(name).ok_or_else(missing_column)?;
                if &part.schema()[index].1 != data_type {
                    return Err(invalid("dimension column type disagrees with schema"));
                }
                let column = &part.columns.get()[index];
                let integers = column.integer_probe(part.selected_positions());
                for lane in 0..part.len() {
                    check_lane_controls(controls, cells.len())?;
                    let cell = if let Some(keys) = &integers {
                        keys.key(lane).map_or(Cell::Null, Cell::Integer)
                    } else {
                        column
                            .cell(part.position(lane)?)?
                            .dimension_carrier(data_type)
                    };
                    cells.push(cell);
                }
            }
            columns.push(Column::from_dimension_cells(controls, data_type, &cells)?);
        }
        Self::from_views(controls, schema, &columns, rows, None)
    }

    fn concat_values(
        controls: &QueryExecutionControls,
        schema: &[(ColumnName, DataType)],
        parts: &[Self],
        rows: usize,
    ) -> Result<Self, QueryError> {
        let mut scratch =
            controls.reserve_query_memory(mul(mul(rows, schema.len())?, size_of::<Value>())?)?;
        let mut columns = vec![Vec::with_capacity(rows); schema.len()];
        let mut lane = 0_usize;
        for part in parts {
            let positions = schema
                .iter()
                .map(|(name, _)| part.column_index(name).ok_or_else(missing_column))
                .collect::<Result<Vec<_>, _>>()?;
            for part_lane in 0..part.len() {
                controls.check_interruption_at(lane)?;
                lane += 1;
                for (column, position) in columns.iter_mut().zip(&positions) {
                    let value = part.cell(*position, part_lane)?.to_owned();
                    #[cfg(test)]
                    MATERIALIZED.with(|count| count.set(count.get() + 1));
                    scratch.try_grow(value_clone_bytes(&value)?)?;
                    column.push(value);
                }
            }
        }
        Self::from_columns(controls, schema, &columns, rows, None)
    }
}

fn missing_column() -> QueryError {
    QueryError::General("typed star join column is missing from its batch".to_owned())
}
