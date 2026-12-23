//! Admits a projection's output and hands its rows on with exactly their own memory.
use super::{batch, check_timeout, reserve_projection_output_before_building, QueryError};
use crate::sql::SelectItem;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) struct ProjectionOutputMemory {
    memory: QueryMemoryReservation,
    /// The input came from an operator that owns its rows' memory.
    operator_input: bool,
    copies: bool,
}

impl ProjectionOutputMemory {
    pub(super) fn admit(
        controls: &QueryExecutionControls,
        batches: &[batch::Batch],
        projection: &[SelectItem],
    ) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        let copies = projection.iter().all(|item| match item {
            SelectItem::Wildcard
            | SelectItem::Column { .. }
            | SelectItem::WindowFunction { .. } => true,
            SelectItem::Function { function, .. } => {
                crate::sql::functions::is_aggregate_function(&function.name)
            }
            SelectItem::Expr { .. } => false,
        });
        Ok(Self {
            memory: reserve_projection_output_before_building(controls, batches, projection)?,
            operator_input: batches
                .iter()
                .flatten()
                .any(|row| row.operator_memory().is_some()),
            copies,
        })
    }

    /// Charges the projected rows for what they hold and releases the rows they
    /// were made from. Reports whether an operator's rows were projected.
    ///
    /// On error the rows are dropped before their memory is released.
    pub(super) fn settle(
        self,
        controls: &QueryExecutionControls,
        batches: &mut Vec<batch::Batch>,
    ) -> Result<bool, QueryError> {
        if let Err(error) = check_timeout(controls) {
            *batches = Vec::new();
            return Err(error);
        }
        if let Err(error) = batch::settle(controls, batches, Some(self.memory)) {
            *batches = Vec::new();
            return Err(error.into());
        }
        if self.operator_input && !self.copies {
            crate::executor::typed_batch::relational_diagnostics::publish(
                "projection",
                "scalar_expression_projection",
            );
        }
        Ok(self.operator_input && batches.iter().any(|batch| !batch.is_empty()))
    }
}

#[cfg(test)]
#[path = "projection_handoff_tests.rs"]
mod tests;
