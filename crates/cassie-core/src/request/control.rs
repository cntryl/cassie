//! The request controls a subsystem needs without depending on the engine.

use super::accounted::AccountingError;

/// Interruption, memory admission and error conversion supplied by the caller.
///
/// Subsystem crates write operators generically over this trait. The engine
/// implements it for its query execution controls, so moved code keeps the
/// engine's exact interruption checks, memory charges and diagnostics.
pub trait ExecutionControl {
    /// The caller's error type. Accounting overflow converts into it.
    type Error: From<AccountingError>;

    /// A memory reservation released when dropped.
    type Reservation;

    /// Stops work when the request is canceled or past its deadline.
    ///
    /// # Errors
    /// Returns the caller's cancellation or deadline error.
    fn check_interruption(&self) -> Result<(), Self::Error>;

    /// Admits `bytes` of request memory.
    ///
    /// # Errors
    /// Returns the caller's memory budget error when the request would exceed it.
    fn reserve(&self, bytes: usize) -> Result<Self::Reservation, Self::Error>;
}
