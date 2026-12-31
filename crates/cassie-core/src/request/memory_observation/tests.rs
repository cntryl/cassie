use super::{measure, AccountingOperations};
use crate::request::{RequestMemory, RequestMemoryRefusal};

/// Refs #2098
#[test]
fn should_count_the_local_lease_lifecycle() {
    // Arrange
    let memory = RequestMemory::new(8);

    // Act
    let (refusal, counts) = measure(|| {
        let lease = memory.reserve(8).expect("first lease");
        let refusal = memory.reserve_classified(1);
        drop(lease);
        drop(memory.reserve(8).expect("repeated lease"));
        drop(memory.reserve(0).expect("empty lease"));
        refusal
    });

    // Assert
    assert!(matches!(refusal, Err(RequestMemoryRefusal::LocalLimit(_))));
    assert_eq!(
        counts.root,
        AccountingOperations {
            used_loads: 3,
            cas_successes: 2,
            cas_failures: counts.root.cas_failures,
            peak_loads: 2,
            peak_updates: 1,
            used_releases: 2,
            refusal_updates: 1,
            ..AccountingOperations::default()
        }
    );
    assert_eq!(counts.linked, AccountingOperations::default());
    assert_eq!(counts.total(), 11 + counts.root.cas_failures);
    assert_eq!(memory.current_bytes(), 0);
}

/// Refs #2098
#[test]
fn should_count_the_shared_limit_rollback() {
    // Arrange
    let shared = RequestMemory::new(8);
    let memory = RequestMemory::with_shared_budget(16, &shared);

    // Act
    let (refusal, counts) = measure(|| {
        let lease = memory.reserve(8).expect("first shared lease");
        let refusal = memory.reserve_classified(1);
        drop(lease);
        refusal
    });

    // Assert
    assert!(matches!(refusal, Err(RequestMemoryRefusal::Shared(_))));
    assert_eq!(
        counts.root,
        AccountingOperations {
            used_loads: 2,
            cas_successes: 1,
            cas_failures: counts.root.cas_failures,
            peak_loads: 1,
            peak_updates: 1,
            used_releases: 1,
            ..AccountingOperations::default()
        }
    );
    assert_eq!(
        counts.linked,
        AccountingOperations {
            used_loads: 2,
            cas_successes: 2,
            cas_failures: counts.linked.cas_failures,
            admitted_adds: 1,
            admitted_subtracts: 1,
            used_rollbacks: 1,
            used_releases: 1,
            peak_loads: 1,
            peak_updates: 1,
            refusal_updates: 1,
            ..AccountingOperations::default()
        }
    );
    assert_eq!(
        counts.total(),
        17 + counts.root.cas_failures + counts.linked.cas_failures
    );
    assert_eq!(memory.current_bytes(), 0);
    assert_eq!(shared.current_bytes(), 0);
}
