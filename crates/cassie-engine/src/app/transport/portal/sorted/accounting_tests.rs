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

#[test]
fn should_hold_the_active_native_charge_until_the_last_worker_exposure_drops() {
    // Arrange
    use super::{ActiveSortSpillMemory, Ownership};
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    let runtime = RuntimeState::new(CassieRuntimeLimits {
        query_memory_budget_bytes: 4096,
        shared_query_memory_budget_bytes: NonZeroUsize::new(16 * 1024),
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let request = runtime.query_controls(Instant::now());
    let connection = runtime.query_controls(Instant::now());
    let instance = Arc::new(Semaphore::new(1));
    let slots = Arc::new(Semaphore::new(1));
    let owner = Arc::new(Ownership {
        allowance: connection.reserve_query_memory(32).unwrap(),
        _instance_permit: Arc::clone(&instance).try_acquire_owned().unwrap(),
        _connection_permit: Arc::clone(&slots).try_acquire_owned().unwrap(),
    });
    let active = ActiveSortSpillMemory::reserve(&request, &owner).unwrap();
    let worker = active.clone();
    let charged = request.current_query_memory_bytes();

    // Act
    drop((active, owner));
    let while_worker_lives = request.current_query_memory_bytes();
    let held = (instance.available_permits(), slots.available_permits());
    drop(worker);

    // Assert
    assert!(charged >= 32);
    assert_eq!(while_worker_lives, charged);
    assert_eq!(held, (0, 0));
    assert_eq!(request.current_query_memory_bytes(), 0);
    assert_eq!(connection.current_query_memory_bytes(), 0);
    assert_eq!(
        (instance.available_permits(), slots.available_permits()),
        (1, 1)
    );
}

/// Refs #1674. The two output fields share the ordinary DataRow length word.
#[test]
fn should_charge_binary_integer_and_null_frames_at_the_wire_boundary() {
    // Arrange
    use super::Encoding;

    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
    let connection = runtime.query_controls(Instant::now());
    let mut wire = Encoding {
        order: &[],
        fields: &[],
        connection: &connection,
        binary_id_bytes: Some(4),
        frame_limit: 19,
    };

    // Act
    let exact = wire.check_frame(Some(i64::from(i32::MIN)), "x");
    let oversized = wire.check_frame(Some(i64::from(i32::MIN)), "xy");
    wire.frame_limit = 14;
    let nulls = wire.check_frame(None, "");

    // Assert
    assert!(exact.is_ok());
    assert!(oversized.is_err());
    assert!(nulls.is_ok());
}
