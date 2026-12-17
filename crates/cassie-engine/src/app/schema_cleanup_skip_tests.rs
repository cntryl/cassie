//! The per-request cleanup check skips its storage scan only while no commit
//! landed since a check left nothing pending.
use super::Cassie;
use crate::config::CassieRuntimeConfig;

fn started() -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    cassie
}

#[test]
fn should_skip_the_cleanup_scan_after_a_check_left_nothing_pending() {
    // Arrange
    let cassie = started();
    cassie.run_deferred_schema_cleanup().unwrap();

    // Act
    let generation = cassie.midge.schema_cleanup_check_generation();

    // Assert
    assert_eq!(generation, None);
}

#[test]
fn should_complete_a_cleanup_committed_after_a_clean_check() {
    // Arrange
    let cassie = started();
    cassie.run_deferred_schema_cleanup().unwrap();
    cassie.midge.defer_drop_view("public.late_view", 0).unwrap();

    // Act
    cassie.run_deferred_schema_cleanup().unwrap();

    // Assert
    assert_eq!(cassie.midge.pending_schema_cleanups().unwrap(), Vec::new());
}

#[test]
fn should_complete_a_blocked_cleanup_once_its_epoch_ends() {
    // Arrange
    let cassie = started();
    let running = cassie.runtime.begin_running_query();
    let epoch = cassie.runtime.schema_epoch();
    cassie
        .midge
        .defer_drop_view("public.held_view", epoch)
        .unwrap();
    cassie.run_deferred_schema_cleanup().unwrap();
    let held = cassie.midge.pending_schema_cleanups().unwrap().len();
    drop(running);

    // Act
    cassie.run_deferred_schema_cleanup().unwrap();

    // Assert
    assert_eq!(held, 1);
    assert_eq!(cassie.midge.pending_schema_cleanups().unwrap(), Vec::new());
}
