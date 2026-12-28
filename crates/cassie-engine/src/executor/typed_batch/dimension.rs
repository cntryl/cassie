//! Assemble the surviving pages of one star dimension in logical row order.
use super::{QueryError, TypedBatch};
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{mul, value_clone_bytes};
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
        let rows = parts.iter().map(Self::len).sum::<usize>();
        let mut scratch =
            controls.reserve_query_memory(mul(mul(rows, schema.len())?, size_of::<Value>())?)?;
        let mut columns = vec![Vec::with_capacity(rows); schema.len()];
        let mut lane = 0_usize;
        for part in parts {
            let positions = schema
                .iter()
                .map(|(name, _)| {
                    part.column_index(name).ok_or_else(|| {
                        QueryError::General(
                            "typed star join column is missing from its batch".to_owned(),
                        )
                    })
                })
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
