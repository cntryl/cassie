//! Typed row conversion, sample selection and selection-aware column access.
pub mod aggregate;
pub mod batch;
pub mod column_vector_eligibility;
pub mod error;
pub mod join;
pub mod ordering;
pub mod retrieval;
pub mod scan;
pub mod table_sample_policy;
pub mod typed_batch;
pub mod typed_read_policy;
pub mod validity;
use validity::Validity;
#[cfg(test)]
mod tests;

/// The stored integer lanes of one column, seen through a batch's selection.
pub struct IntegerLanes<'a> {
    values: &'a [i64],
    validity: &'a Validity,
    selection: Option<&'a [usize]>,
    len: usize,
}

impl<'a> IntegerLanes<'a> {
    #[must_use]
    pub const fn new(
        values: &'a [i64],
        validity: &'a Validity,
        selection: Option<&'a [usize]>,
        len: usize,
    ) -> Self {
        Self {
            values,
            validity,
            selection,
            len,
        }
    }
}
impl IntegerLanes<'_> {
    /// Visits every non-NULL value in lane order.
    ///
    /// # Errors
    /// Interruption, or the first error `visit` returns.
    ///
    /// # Panics
    /// Panics when the batch length or a selected position exceeds the column domain.
    pub fn try_for_each_valid<E>(
        &self,
        mut check: impl FnMut(usize) -> Result<(), E>,
        mut visit: impl FnMut(i64) -> Result<(), E>,
    ) -> Result<(), E> {
        match self.selection {
            None => {
                for (lane, value) in self.values[..self.len].iter().enumerate() {
                    check(lane)?;
                    if self.validity.is_valid(lane) {
                        visit(*value)?;
                    }
                }
            }
            Some(positions) => {
                for (lane, &position) in positions.iter().enumerate() {
                    check(lane)?;
                    if self.validity.is_valid(position) {
                        visit(self.values[position])?;
                    }
                }
            }
        }
        Ok(())
    }
}
