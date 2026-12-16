//! One integer column's values in a batch's lane order, read without the
//! per-lane position, domain, and storage dispatch of [`TypedBatch::cell`].
//!
//! Every lane still checks interruption as an operator loop must: cancellation
//! on each lane and the deadline at [`check_lane_controls`]'s interval.

use super::validity::Validity;
use super::{check_lane_controls, QueryError, TypedBatch};
use crate::runtime::QueryExecutionControls;

/// The stored integer lanes of one column, seen through a batch's selection.
pub(crate) struct IntegerLanes<'a> {
    values: &'a [i64],
    validity: &'a Validity,
    selection: Option<&'a [usize]>,
    len: usize,
}

impl TypedBatch {
    /// The integer lanes of `column` when it stores integers directly over
    /// the whole batch domain; `None` keeps the caller on [`Self::cell`].
    pub(crate) fn integer_lanes(&self, column: usize) -> Option<IntegerLanes<'_>> {
        let column = self.columns.get().get(column)?;
        if column.len() < self.domain {
            return None;
        }
        let (values, validity) = column.integer_lanes()?;
        Some(IntegerLanes {
            values,
            validity,
            selection: self.selected_positions(),
            len: self.len(),
        })
    }

    /// The base-domain position of each logical lane, when a selection
    /// narrows the batch.
    pub(super) fn selected_positions(&self) -> Option<&[usize]> {
        self.selection
            .as_ref()
            .map(|selection| selection.get().as_slice())
    }
}

impl IntegerLanes<'_> {
    /// Visits every non-NULL value in lane order.
    ///
    /// # Errors
    /// Interruption, or the first error `visit` returns.
    pub(crate) fn try_for_each_valid(
        &self,
        controls: &QueryExecutionControls,
        mut visit: impl FnMut(i64) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        match self.selection {
            None => {
                for (lane, value) in self.values[..self.len].iter().enumerate() {
                    check_lane_controls(controls, lane)?;
                    if self.validity.is_valid(lane) {
                        visit(*value)?;
                    }
                }
            }
            Some(positions) => {
                for (lane, &position) in positions.iter().enumerate() {
                    check_lane_controls(controls, lane)?;
                    if self.validity.is_valid(position) {
                        visit(self.values[position])?;
                    }
                }
            }
        }
        Ok(())
    }
}
