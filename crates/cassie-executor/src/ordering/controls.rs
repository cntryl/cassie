//! Interruption and query-memory hooks the ordering builders call back into.
use super::error::SortKeyError;
use cassie_core::request::accounted::AccountingError;

/// Controls a sort-key builder consults while it copies, admits and checks work.
///
/// The engine implements this for its query execution controls; the error type
/// carries interruption and budget failures back unchanged.
pub trait SortKeyControls {
    /// Error returned by interruption checks and reservations.
    type Error: From<SortKeyError> + From<AccountingError>;
    /// Query-memory reservation; dropping it releases the admitted bytes.
    type Reservation;

    /// Fails when the surrounding query was canceled or its deadline elapsed.
    ///
    /// # Errors
    /// Returns the caller's interruption error.
    fn check_interruption(&self) -> Result<(), Self::Error>;

    /// Admits `bytes` of query memory for the duration of the returned reservation.
    ///
    /// # Errors
    /// Returns the caller's budget error when `bytes` cannot be admitted.
    fn reserve_query_memory(&self, bytes: usize) -> Result<Self::Reservation, Self::Error>;
}
