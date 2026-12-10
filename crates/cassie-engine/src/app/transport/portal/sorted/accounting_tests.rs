use super::TransferAdmission;
use crate::config::CassieRuntimeLimits;
use crate::runtime::RuntimeState;
use std::num::NonZeroUsize;
use std::time::Instant;

#[test]
fn should_release_the_tentative_transfer_charge_when_the_connection_refuses() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits {
        query_memory_budget_bytes: 16,
        shared_query_memory_budget_bytes: NonZeroUsize::new(64),
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let request = runtime.query_controls(Instant::now());
    let connection = runtime.query_controls(Instant::now());
    let available_request = request.reserve_query_memory(0).unwrap();
    let old_owner = connection.reserve_query_memory(8).unwrap();

    // Act
    let refused = TransferAdmission::reserve(9, &available_request, &connection);

    // Assert
    assert!(refused.is_err());
    assert_eq!(request.current_query_memory_bytes(), 0);
    assert_eq!(connection.current_query_memory_bytes(), old_owner.bytes());
    assert!(TransferAdmission::reserve(8, &available_request, &connection).is_ok());
}
