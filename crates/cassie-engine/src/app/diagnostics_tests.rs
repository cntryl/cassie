//! Readiness reports every storage state that refuses work.
use super::{readiness, StorageHealth};
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;

fn healthy() -> StorageHealth {
    StorageHealth {
        started: true,
        recovery_required: false,
        cloud_unavailable: false,
        writer_fenced: false,
    }
}

#[test]
fn should_report_a_fenced_writer_as_not_ready() {
    // Arrange
    let health = StorageHealth {
        writer_fenced: true,
        ..healthy()
    };

    // Act
    let reported = readiness(&health);

    // Assert
    assert_eq!(reported, ("storage_fenced", false));
}

#[test]
fn should_report_a_started_healthy_server_as_ready() {
    // Arrange
    let health = healthy();

    // Act
    let reported = readiness(&health);

    // Assert
    assert_eq!(reported, ("ok", true));
}

#[test]
fn should_report_a_started_memory_server_as_ready() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");

    // Act
    let health = cassie.health();

    // Assert
    assert_eq!(health["status"], "ok", "{health}");
    assert_eq!(health["ready"], true);
}
