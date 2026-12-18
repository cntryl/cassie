use super::TypedBatch;
use cassie_executor::IntegerLanes;
impl TypedBatch {
    /// The integer lanes of `column` when it stores integers directly over
    /// the whole batch domain; `None` keeps the caller on [`Self::cell`].
    pub(crate) fn integer_lanes(&self, column: usize) -> Option<IntegerLanes<'_>> {
        let column = self.columns.get().get(column)?;
        if column.len() < self.domain {
            return None;
        }
        let (values, validity) = column.integer_lanes()?;
        Some(IntegerLanes::new(
            values,
            validity,
            self.selected_positions(),
            self.len(),
        ))
    }

    /// The base-domain position of each logical lane, when a selection
    /// narrows the batch.
    pub(super) fn selected_positions(&self) -> Option<&[usize]> {
        self.selection
            .as_ref()
            .map(|selection| selection.get().as_slice())
    }
}
