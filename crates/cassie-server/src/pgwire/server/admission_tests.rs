use std::sync::Arc;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

#[test]
fn should_reject_listener_admission_overrides_before_trying_to_bind() {
    // Arrange
    let mut override_config = CassieRuntimeConfig::default();
    let cassie = Arc::new(Cassie::new_in_memory_with_config(override_config.clone()).unwrap());
    let maximum = tokio::sync::Semaphore::MAX_PERMITS;
    override_config.limits.pgwire_max_overflow_connections = maximum + 1;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Act
    let result = runtime.block_on(super::run(
        "invalid listener address".to_string(),
        cassie,
        override_config,
    ));

    // Assert
    assert!(matches!(result, Err(CassieError::Configuration(message))
        if message.contains("CASSIE_PGWIRE_MAX_OVERFLOW_CONNECTIONS") && message.contains(&maximum.to_string())));
}
