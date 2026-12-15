//! Memory storage keeps writing through host stalls far beyond the default lease.
use std::time::Duration;

use super::MEMORY_LEASE_TTL;
use crate::adapter::Midge;

#[test]
fn should_tolerate_a_renewal_a_full_day_late_in_memory_storage() {
    // Arrange
    // Midge renews after a third of the TTL and fences a renewal later than
    // the remaining two thirds.
    let tolerated_delay = MEMORY_LEASE_TTL / 3 * 2;

    // Act
    let tolerates_a_day = tolerated_delay >= Duration::from_secs(24 * 60 * 60);

    // Assert
    assert!(tolerates_a_day, "tolerates only {tolerated_delay:?}");
}

#[test]
fn should_open_memory_storage_with_a_healthy_writer_lease() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory storage");

    // Act
    let fenced = midge.writer_fenced();

    // Assert
    assert!(!fenced);
}
