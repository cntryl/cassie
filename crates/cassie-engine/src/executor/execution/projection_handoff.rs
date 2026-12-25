//! Admits a projection's output and hands its rows on with exactly their own memory.
use super::{batch, check_timeout, reserve_projection_output_before_building, QueryError};
use crate::app::CassieSession;
use crate::executor::projection::ValueCharge;
use crate::sql::SelectItem;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, value_clone_bytes};

/// The most rows projected before the rows they replace are discounted, and the
/// results that make the next discount come sooner.
const CHECKED_ROWS: usize = 64;
const CHECKED_BYTES: usize = 1024 * 1024;

pub(super) struct ProjectionOutputMemory {
    memory: QueryMemoryReservation,
    /// What the rows projected so far hold beyond the rows they replaced.
    grown: usize,
    /// The input came from an operator that owns its rows' memory.
    operator_input: bool,
    copies: bool,
}

impl ProjectionOutputMemory {
    pub(super) fn admit(
        controls: &QueryExecutionControls,
        session: Option<&CassieSession>,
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
            memory: reserve_projection_output_before_building(
                controls, session, batches, projection,
            )?,
            grown: 0,
            operator_input: batches
                .iter()
                .flatten()
                .any(|row| row.operator_memory().is_some()),
            copies,
        })
    }

    /// Projects `batches` a few rows at a time, and charges what each few hold
    /// in place of the rows they were made from.
    pub(super) fn project(
        &mut self,
        controls: &QueryExecutionControls,
        batches: Vec<batch::Batch>,
        mut project: impl FnMut(
            Vec<batch::Batch>,
            &mut ValueCharge<'_>,
        ) -> Result<Vec<batch::Batch>, QueryError>,
    ) -> Result<Vec<batch::Batch>, QueryError> {
        if self.copies {
            return project(batches, &mut |_| Ok(()));
        }
        let mut output = Vec::with_capacity(batches.len());
        let mut rows = 1;
        for batch in batches {
            let mut projected = Vec::with_capacity(batch.len());
            let mut input = batch.into_iter();
            while input.len() > 0 {
                let chunk = input.by_ref().take(rows).collect::<Vec<_>>();
                let before = batch::rows_bytes(&chunk)?;
                let chunk = self.charge_values(|charge| project(vec![chunk], charge))?;
                let after = batch::rows_bytes(chunk.iter().flatten())?;
                projected.extend(chunk.into_iter().flatten());
                self.charge(before, after)?;
                check_timeout(controls)?;
                rows = if after > CHECKED_BYTES {
                    rows.div_ceil(2)
                } else {
                    (rows * 2).min(CHECKED_ROWS)
                };
            }
            output.push(projected);
        }
        Ok(output)
    }

    /// Charges each value `build` computes before the next one. An expression's
    /// result can be far larger than the admitted estimate.
    pub(super) fn charge_values<T>(
        &mut self,
        build: impl FnOnce(&mut ValueCharge<'_>) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        let memory = &mut self.memory;
        let mut held = self.grown;
        build(&mut |value| {
            held = add(held, value_clone_bytes(value)?)?;
            memory.try_grow(held.saturating_sub(memory.bytes()))?;
            Ok(())
        })
    }

    pub(super) fn into_reservation(self) -> QueryMemoryReservation {
        self.memory
    }

    /// Charges rows that took the place of `before` bytes and hold `after`.
    pub(super) fn charge(&mut self, before: usize, after: usize) -> Result<(), QueryError> {
        self.grown = self.grown.saturating_add(after.saturating_sub(before));
        self.memory
            .try_grow(self.grown.saturating_sub(self.memory.bytes()))
            .map_err(QueryError::from)
    }

    /// Charges the projected rows for what they hold and releases the rows they
    /// were made from.
    ///
    /// On error the rows are dropped before their memory is released.
    pub(super) fn settle(
        self,
        controls: &QueryExecutionControls,
        batches: &mut Vec<batch::Batch>,
    ) -> Result<(), QueryError> {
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
        Ok(())
    }
}

#[cfg(test)]
#[path = "projection_handoff_tests.rs"]
mod tests;
