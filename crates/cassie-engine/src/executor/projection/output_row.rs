//! Output rows that share what is the same in every one of them.
use std::sync::Arc;

use super::ProjectionOp;
use crate::executor::batch::{BatchRow, RowEntries, SharedShape};
use crate::types::{ColumnName, DataType, Value};

/// Builds a projection's rows. Consecutive rows with equal types share one
/// list of them, and wide rows with equal names share one lookup.
#[derive(Default)]
pub(crate) struct OutputRows {
    types: Option<Arc<Vec<DataType>>>,
    shape: Option<(Vec<ColumnName>, SharedShape)>,
}

impl OutputRows {
    pub(super) fn row(
        &mut self,
        values: RowEntries,
        types: Option<Arc<Vec<DataType>>>,
    ) -> BatchRow {
        if types != self.types {
            self.types = types;
        }
        let row = if SharedShape::saves_a_lookup(values.len()) {
            self.shape(&values).row(values)
        } else {
            BatchRow::from_projected_values(values)
        };
        row.with_optional_data_types(self.types.clone())
    }

    fn shape(&mut self, values: &[(ColumnName, Value)]) -> SharedShape {
        if let Some((names, shape)) = &self.shape {
            if names.len() == values.len()
                && names.iter().zip(values).all(|(name, (own, _))| name == own)
            {
                return shape.clone();
            }
        }
        let shape = SharedShape::default();
        let names = values.iter().map(|(name, _)| name.clone()).collect();
        self.shape = Some((names, shape.clone()));
        shape
    }
}

/// The most values one output row can have.
pub(super) fn width(ops: &[ProjectionOp], input: usize) -> usize {
    ops.iter()
        .map(|op| match op {
            ProjectionOp::Wildcard => input,
            _ => 1,
        })
        .sum()
}
