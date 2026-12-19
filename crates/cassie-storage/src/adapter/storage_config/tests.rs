use std::collections::HashMap;
use std::path::Path;

use cntryl_midge::{Storage, WriteOptions};

use super::{endpoint_is_loopback, open_config_from, WritePolicy};

fn reader(values: HashMap<&'static str, &'static str>) -> impl Fn(&str) -> Option<String> {
    move |key| values.get(key).map(ToString::to_string)
}

#[test]
fn should_apply_supplied_limits_to_environment_selected_memory() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_MODE", "memory"),
        ("CASSIE_STORAGE_MEMORY_BUDGET_BYTES", "1"),
    ]));

    // Act
    let config = super::open_config_from_with_memory_limits(
        Path::new("./unused"),
        &read,
        Some(64 * 1024 * 1024),
        Some(16 * 1024 * 1024),
    )
    .expect("supplied runtime settings override ambient native settings");

    // Assert
    assert!(matches!(config.open_options.storage(), Storage::InMemory));
    assert_eq!(config.open_options.memory_budget_bytes(), 64 * 1024 * 1024);
    assert_eq!(config.open_options.memtable_size_limit(), 16 * 1024 * 1024);
}

#[test]
fn should_apply_supplied_limits_to_environment_selected_local_storage() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_MODE", "local")]));

    // Act
    let options = super::open_config_from_with_memory_limits(
        Path::new("./unused"),
        &read,
        Some(192 * 1024 * 1024),
        Some(32 * 1024 * 1024),
    )
    .expect("local storage with explicit memory limits")
    .open_options;

    // Assert
    assert_eq!(options.memory_budget_bytes(), 192 * 1024 * 1024);
    assert_eq!(options.memtable_size_limit(), 32 * 1024 * 1024);
}

#[test]
fn should_keep_the_previous_cloud_replay_profile_with_supplied_native_limits() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "sqrzl-s3"),
    ]));
    let default = open_config_from(Path::new("./unused"), &read)
        .expect("existing native open profile")
        .open_options;

    // Act
    let supplied = super::open_config_from_with_memory_limits(
        Path::new("./unused"),
        &read,
        Some(192 * 1024 * 1024),
        Some(32 * 1024 * 1024),
    )
    .expect("cloud storage with previous native reopen options")
    .open_options;

    // Assert
    assert_eq!(supplied.memory_budget(), cntryl_midge::MemoryBudget::Auto);
    assert_eq!(
        supplied.memory_budget_bytes(),
        default.memory_budget_bytes()
    );
    assert_eq!(
        supplied.memtable_size_limit(),
        default.memtable_size_limit()
    );
    assert_eq!(
        supplied.memtable_flush_threshold(),
        default.memtable_flush_threshold()
    );
    assert_eq!(
        supplied.transaction_memory_pool_size(),
        default.transaction_memory_pool_size()
    );
    assert_eq!(
        supplied.cloud_write_policy_value(),
        default.cloud_write_policy_value()
    );
}

#[test]
fn should_preserve_cloud_open_eligibility_with_an_oversized_memtable_override() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "sqrzl-s3"),
    ]));

    // Act
    let config = super::open_config_from_with_memory_limits(
        Path::new("./unused"),
        &read,
        Some(192 * 1024 * 1024),
        Some(128 * 1024 * 1024),
    );

    // Assert
    assert!(config.is_ok(), "cloud can reopen with its previous profile");
}

#[test]
fn should_build_cloud_storage_with_the_same_provider_vocabulary_as_fitz() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "aws-s3"),
        ("CASSIE_STORAGE_BUCKET", "cassie-production"),
        ("CASSIE_STORAGE_REGION", "us-east-1"),
        ("CASSIE_STORAGE_PREFIX", "tenant/cassie"),
    ]);

    // Act
    let options = open_config_from(Path::new("./unused"), &reader(values))
        .expect("cloud options")
        .open_options;

    // Assert
    let Storage::Cloud { topology, .. } = options.storage() else {
        panic!("expected cloud storage");
    };
    assert_eq!(topology.wal().prefix(), "tenant/cassie");
    assert_eq!(topology.sst().prefix(), "tenant/cassie");
    assert_eq!(topology.control().prefix(), "tenant/cassie");
}

#[test]
fn should_configure_writer_generation_from_environment() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "local"),
        ("CASSIE_STORAGE_WRITER_GENERATION", "17"),
    ]);

    // Act
    let config =
        open_config_from(Path::new("./unused"), &reader(values)).expect("writer-handoff config");

    // Assert
    let handoff = config.writer_handoff.expect("enabled writer handoff");
    assert_eq!(handoff.generation.get(), 17);
    assert_eq!(handoff.transaction_drain_grace, None);
}

#[test]
fn should_configure_transaction_drain_grace_from_environment() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "local"),
        ("CASSIE_STORAGE_WRITER_GENERATION", "17"),
        ("CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS", "700"),
    ]);

    // Act
    let config =
        open_config_from(Path::new("./unused"), &reader(values)).expect("writer-handoff config");

    // Assert
    let handoff = config.writer_handoff.expect("enabled writer handoff");
    assert_eq!(
        handoff.transaction_drain_grace,
        Some(std::time::Duration::from_millis(700))
    );
}

#[test]
fn should_leave_writer_handoff_disabled_when_generation_is_unset() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_MODE", "local")]));

    // Act
    let config = open_config_from(Path::new("./unused"), &read).expect("local config");

    // Assert
    assert!(config.writer_handoff.is_none());
}

#[test]
fn should_preserve_midge_default_drain_grace_when_unset() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_WRITER_GENERATION", "21")]));

    // Act
    let config = open_config_from(Path::new("./unused"), &read).expect("writer-handoff config");

    // Assert
    assert_eq!(
        config
            .writer_handoff
            .expect("enabled writer handoff")
            .transaction_drain_grace,
        None
    );
}

#[test]
fn should_reject_writer_drain_grace_without_generation() {
    // Arrange
    let read = reader(HashMap::from([(
        "CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS",
        "700",
    )]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("partial writer-handoff config must fail");

    // Assert
    assert!(error.to_string().contains(
        "CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS requires CASSIE_STORAGE_WRITER_GENERATION"
    ));
}

#[test]
fn should_reject_zero_writer_generation() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_WRITER_GENERATION", "0")]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("zero writer generation must fail");

    // Assert
    assert!(error
        .to_string()
        .contains("CASSIE_STORAGE_WRITER_GENERATION must be a positive unsigned integer"));
}

#[test]
fn should_reject_malformed_writer_drain_grace() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_WRITER_GENERATION", "1"),
        ("CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS", "later"),
    ]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("malformed writer drain grace must fail");

    // Assert
    assert!(error
        .to_string()
        .contains("CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS must be an unsigned millisecond count"));
}

#[test]
fn should_reject_overflowed_writer_drain_grace() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_WRITER_GENERATION", "1"),
        (
            "CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS",
            "18446744073709551616",
        ),
    ]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("overflowed writer drain grace must fail");

    // Assert
    assert!(error
        .to_string()
        .contains("CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS must be an unsigned millisecond count"));
}

#[test]
fn should_reject_writer_handoff_in_memory_storage_mode() {
    // Arrange
    let read = reader(HashMap::from([
        ("CASSIE_STORAGE_MODE", "memory"),
        ("CASSIE_STORAGE_WRITER_GENERATION", "1"),
    ]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("memory mode cannot configure writer handoff");

    // Assert
    assert!(error
        .to_string()
        .contains("Midge writer handoff requires local or cloud storage"));
}

#[test]
fn should_reject_writer_handoff_for_explicit_memory_constructors() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_WRITER_GENERATION", "1")]));

    // Act
    let error = super::reject_handoff_for_memory_storage_from(&read)
        .expect_err("explicit memory constructor must reject handoff config");

    // Assert
    assert!(error
        .to_string()
        .contains("Midge writer handoff requires local or cloud storage"));
}

#[test]
fn should_reject_empty_writer_generation() {
    // Arrange
    let read = reader(HashMap::from([("CASSIE_STORAGE_WRITER_GENERATION", "")]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("empty writer generation must fail");

    // Assert
    assert!(error
        .to_string()
        .contains("CASSIE_STORAGE_WRITER_GENERATION must not be empty when set"));
}

#[test]
fn should_reject_overflowed_writer_generation() {
    // Arrange
    let read = reader(HashMap::from([(
        "CASSIE_STORAGE_WRITER_GENERATION",
        "18446744073709551616",
    )]));

    // Act
    let error = open_config_from(Path::new("./unused"), &read)
        .expect_err("overflowed writer generation must fail");

    // Assert
    assert!(error
        .to_string()
        .contains("CASSIE_STORAGE_WRITER_GENERATION must be a positive unsigned integer"));
}

#[test]
fn should_accept_the_sqrzl_emulator_default_loopback_endpoint() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "sqrzl-s3"),
    ]);

    // Act
    let options = open_config_from(Path::new("./unused"), &reader(values));

    // Assert
    assert!(options.is_ok(), "default sqrzl endpoint is loopback");
}

#[test]
fn should_reject_sqrzl_storage_providers_pointed_at_a_non_loopback_endpoint() {
    // Arrange
    for provider in ["sqrzl-s3", "sqrzl-azure", "sqrzl-gcs"] {
        let values = HashMap::from([
            ("CASSIE_STORAGE_MODE", "cloud"),
            ("CASSIE_STORAGE_PROVIDER", provider),
            ("CASSIE_STORAGE_ENDPOINT", "https://storage.example.com"),
        ]);

        // Act
        let error = open_config_from(Path::new("./unused"), &reader(values))
            .expect_err("non-loopback sqrzl endpoint must be rejected");

        // Assert
        assert!(
            error.to_string().contains("loopback"),
            "{provider}: {error}"
        );
    }
}

#[test]
fn should_reject_sqrzl_endpoints_that_hide_a_remote_host_behind_userinfo() {
    // Arrange
    let endpoints = [
        "http://localhost:9000@evil.com",
        "http://127.0.0.1@evil.com:9000",
        "http://[::1]@evil.com",
        "http://admin:secret@127.0.0.1:9000",
        "http://evil.com\\@localhost:9000",
        "http://localhost%40evil.com:9000",
        "http://%6c%6fcalhost:9000",
        "http://127.0.0.1%2eevil.com:9000",
    ];

    for endpoint in endpoints {
        // Act
        let accepted = endpoint_is_loopback(endpoint);

        // Assert
        assert!(!accepted, "{endpoint} must not be treated as loopback");
    }
}

#[test]
fn should_reject_sqrzl_endpoints_that_are_not_strict_loopback_hosts() {
    // Arrange
    let endpoints = [
        "http://localhost.:9000",
        "http://localhost.evil.com:9000",
        "http://127.0.0.1.evil.com:9000",
        "http://0.0.0.0:9000",
        "http://[::]:9000",
        "http://[::ffff:127.0.0.1]:9000",
        "http://::1:9000",
        "localhost:9000",
        "file:///tmp/storage",
        "",
    ];

    for endpoint in endpoints {
        // Act
        let accepted = endpoint_is_loopback(endpoint);

        // Assert
        assert!(!accepted, "{endpoint} must not be treated as loopback");
    }
}

#[test]
fn should_accept_sqrzl_endpoints_on_strict_loopback_hosts() {
    // Arrange
    let endpoints = [
        "http://127.0.0.1:9000",
        "http://127.10.20.30:9000/bucket",
        "http://localhost:9000",
        "HTTP://LOCALHOST:9000",
        "http://LocalHost",
        "http://[::1]:9000",
        "https://[0:0:0:0:0:0:0:1]/path?query#fragment",
    ];

    for endpoint in endpoints {
        // Act
        let accepted = endpoint_is_loopback(endpoint);

        // Assert
        assert!(accepted, "{endpoint} must be treated as loopback");
    }
}

#[test]
fn should_reject_a_provider_name_in_storage_mode() {
    // Arrange
    let values = HashMap::from([("CASSIE_STORAGE_MODE", "aws-s3")]);

    // Act
    let error = open_config_from(Path::new("./unused"), &reader(values))
        .expect_err("provider names are not storage modes");

    // Assert
    assert!(error.to_string().contains("memory, local, or cloud"));
}

#[test]
fn should_map_background_cloud_durability_to_cloud_async_writes() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "aws-s3"),
        ("CASSIE_STORAGE_BUCKET", "cassie-production"),
        ("CASSIE_STORAGE_REGION", "us-east-1"),
        ("CASSIE_STORAGE_CLOUD_DURABILITY", "background"),
    ]);

    // Act
    let config = open_config_from(Path::new("./unused"), &reader(values)).expect("cloud config");

    // Assert
    assert_eq!(config.write_policy.buffered(), WriteOptions::cloud_async());
}

#[test]
fn should_reject_strict_cloud_durability_before_opening_storage() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "aws-s3"),
        ("CASSIE_STORAGE_BUCKET", "cassie-production"),
        ("CASSIE_STORAGE_REGION", "us-east-1"),
        ("CASSIE_STORAGE_CLOUD_DURABILITY", "strict"),
    ]);

    // Act
    let result = open_config_from(Path::new("./unused"), &reader(values));

    // Assert
    assert!(result.is_err());
}

#[test]
fn should_reject_unknown_cloud_durability() {
    // Arrange
    let values = HashMap::from([
        ("CASSIE_STORAGE_MODE", "cloud"),
        ("CASSIE_STORAGE_PROVIDER", "aws-s3"),
        ("CASSIE_STORAGE_BUCKET", "cassie-production"),
        ("CASSIE_STORAGE_REGION", "us-east-1"),
        ("CASSIE_STORAGE_CLOUD_DURABILITY", "eventual"),
    ]);

    // Act
    let error = open_config_from(Path::new("./unused"), &reader(values))
        .expect_err("unknown durability must fail");

    // Assert
    assert!(error.to_string().contains("expected background"));
}

#[test]
fn should_select_wal_backed_buffered_policies() {
    // Arrange
    let cases = [
        (WritePolicy::Local, WriteOptions::buffered()),
        (WritePolicy::CloudBackground, WriteOptions::cloud_async()),
    ];

    // Act
    let actual = cases.map(|(policy, expected)| (policy.replayable(), expected));

    // Assert
    for (actual, expected) in actual {
        assert_eq!(actual, expected);
        assert!(!actual.is_best_effort());
    }
}

#[test]
fn should_use_buffered_policy_for_compatibility_publication() {
    // Arrange
    let cases = [
        (WritePolicy::Local, WriteOptions::buffered()),
        (WritePolicy::CloudBackground, WriteOptions::cloud_async()),
    ];

    // Act
    let actual = cases.map(|(policy, expected)| (policy.compatibility_upgrade(), expected));

    // Assert
    for (actual, expected) in actual {
        assert_eq!(actual, expected);
        assert!(!actual.is_best_effort());
    }
}

#[test]
fn should_preserve_memory_write_policies() {
    // Arrange
    let memory = HashMap::from([("CASSIE_STORAGE_MODE", "memory")]);

    // Act
    let memory = open_config_from(Path::new("./unused"), &reader(memory)).expect("memory config");

    // Assert
    assert_eq!(memory.write_policy.buffered(), WriteOptions::buffered());
}

#[test]
fn should_preserve_local_write_policies() {
    // Arrange
    let local = HashMap::from([("CASSIE_STORAGE_MODE", "local")]);

    // Act
    let local = open_config_from(Path::new("./unused"), &reader(local)).expect("local config");

    // Assert
    assert_eq!(local.write_policy.buffered(), WriteOptions::buffered());
}
