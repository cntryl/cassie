//! Retained heap estimates and exact identity for owned catalog metadata.
//!
//! Snapshot code uses these implementations to admit cloned metadata before copying it and to
//! decide whether staged records changed. Container capacity contributes to heap estimates but
//! does not contribute to exact identity.

use cassie_core::catalog::controlled_name::Parts;
use cassie_core::request::accounted::AccountingError;

/// Query-memory lease that a snapshot capture grows as it admits retained bytes.
pub trait SnapshotReservation {
    /// Error returned when the lease cannot admit additional bytes.
    type Error;

    /// Grows the lease by `additional_bytes`.
    ///
    /// # Errors
    /// Returns the caller's memory-admission error when the budget is exhausted.
    fn try_grow(&mut self, additional_bytes: usize) -> Result<(), Self::Error>;
}

/// Execution behavior needed while measuring or comparing snapshot records.
pub trait SnapshotControls {
    /// Error returned when an operation is interrupted or accounting fails.
    type Error: From<AccountingError>;

    /// AST attachment stored on expressions owned by this snapshot caller.
    type ExpressionAttachment;

    /// Memory lease reserved for a captured snapshot.
    type Reservation: SnapshotReservation<Error = Self::Error>;

    /// Reserves query memory for bytes that a capture is about to retain.
    ///
    /// # Errors
    /// Returns the caller's memory-admission error when the budget is exhausted.
    fn reserve(&self, bytes: usize) -> Result<Self::Reservation, Self::Error>;

    /// Error reported when a snapshot layout cannot be sized.
    fn snapshot_layout_overflow(&self) -> Self::Error;

    /// Parses a catalog name into its admitted identifier parts.
    ///
    /// # Errors
    /// Returns the caller's interruption or name-admission error.
    fn parse_name_parts(&self, raw: &str) -> Result<Option<Parts>, Self::Error>;

    /// Stops a bounded snapshot traversal when the current query is interrupted.
    ///
    /// # Errors
    /// Returns the caller's interruption error.
    fn check_interruption(&self) -> Result<(), Self::Error>;

    /// Measures an expression clone using the caller's existing expression algorithm.
    ///
    /// The returned size includes the expression root's inline slot.
    ///
    /// # Errors
    /// Returns the caller's interruption or expression-accounting error.
    fn expression_clone_bytes(
        &self,
        expression: &cassie_sql::ast::Expr<Self::ExpressionAttachment>,
    ) -> Result<usize, Self::Error>;

    /// Converts an output-map allocation failure into the caller's error type.
    #[doc(hidden)]
    fn delta_map_allocation_error(&self, error: std::collections::TryReserveError) -> Self::Error {
        AccountingError::AccountedAllocation(error).into()
    }
}

// Exhaustive destructuring makes a newly added owned metadata field a compile error until its
// retained backing and exact identity are explicitly included in the snapshot contract.
macro_rules! metadata_heap_impls {
    ($control:ident; $kind:path { $($field:ident),* $(,)? }) => {
        impl<$control: super::SnapshotControls> super::HeapBytes<$control> for $kind {
            fn heap_bytes(
                &self,
                controls: &$control,
            ) -> Result<usize, <$control as super::SnapshotControls>::Error> {
                controls.check_interruption()?;
                let Self { $($field),* } = self;
                let mut bytes = 0;
                $(bytes = cassie_core::request::accounted::retained::add(
                    bytes, $field.heap_bytes(controls)?,
                )?;)*
                Ok(bytes)
            }
        }
        impl<$control: super::SnapshotControls> super::ExactMetadataEq<$control> for $kind {
            fn exact_eq(
                &self,
                other: &Self,
                controls: &$control,
            ) -> Result<bool, <$control as super::SnapshotControls>::Error> {
                controls.check_interruption()?;
                $(if !super::ExactMetadataEq::exact_eq(
                    &self.$field, &other.$field, controls,
                )? { return Ok(false); })*
                Ok(true)
            }
        }
    };
}

macro_rules! metadata_heap {
    ($kind:path { $($field:ident),* $(,)? }) => {
        metadata_heap_impls!(C; $kind { $($field),* });
    };
    ($control:ident; $kind:path { $($field:ident),* $(,)? }) => {
        metadata_heap_impls!($control; $kind { $($field),* });
    };
}
macro_rules! unit_enum_heap {
    ($kind:path { $($variant:ident),* $(,)? }) => {
        impl<C: super::SnapshotControls> super::HeapBytes<C> for $kind {
            fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
                controls.check_interruption()?;
                match self { $(Self::$variant)|* => Ok(0) }
            }
        }
        impl<C: super::SnapshotControls> super::ExactMetadataEq<C> for $kind {
            fn exact_eq(&self, other: &Self, controls: &C) -> Result<bool, C::Error> {
                controls.check_interruption()?;
                Ok(std::mem::discriminant(self) == std::mem::discriminant(other))
            }
        }
    };
}

mod exact_eq;
mod heap;
mod maps;
mod metadata_heap;
mod runtime_reservation;
mod vector_heap;

pub use exact_eq::ExactMetadataEq;
pub use heap::HeapBytes;
pub use maps::{
    clone_delta_map, clone_map, delta_map_bytes, filtered_map, matches_map, name_may_belong_to,
    replace_map, sequence_definition_exact_eq, sequence_definitions_exact_eq,
};

#[cfg(test)]
mod tests;
