//! Acknowledged COPY reports remain successful when finishing is unavailable.
use super::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::{CopyFormat, CopyStatement};
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::DocumentWriteOp;

fn fixture() -> (Cassie, crate::app::CassieSession, String) {
    let config = CassieRuntimeConfig::default();
    assert!(config.limits.execution_result_cache_enabled.is_enabled());
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE copy_finish (id BIGINT PRIMARY KEY, k BIGINT)",
        "CREATE TABLE copy_dim (k BIGINT PRIMARY KEY)",
        "INSERT INTO copy_dim VALUES (1)",
        "INSERT INTO copy_finish VALUES (1,1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("setup");
    }
    let table = crate::catalog::canonical_relation_name(
        &cassie.default_database,
        crate::catalog::DEFAULT_SCHEMA,
        "copy_finish",
    );
    (cassie, session, table)
}

fn count(cassie: &Cassie, session: &crate::app::CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect("query")
        .rows()
        .to_vec()
}

#[test]
fn should_publish_acknowledged_copy_epoch_before_unavailable_finishing() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.refresh_cardinality_stats(&table).expect("old hint");
    let queries = [
        "SELECT COUNT(*) FROM copy_finish",
        "SELECT COUNT(*) FROM copy_finish f JOIN copy_dim d ON f.k=d.k",
    ];
    for sql in queries {
        assert_eq!(count(&cassie, &session, sql), vec![vec![Value::Int64(1)]]);
        assert_eq!(count(&cassie, &session, sql), vec![vec![Value::Int64(1)]]);
    }
    assert!(
        cassie.metrics()["execution_result_cache"]["hits"]
            .as_u64()
            .expect("cache hits")
            > 0
    );
    let old_epoch = cassie.runtime.data_epoch();
    let mut options = cassie.buffered_document_write_options(&table);
    options.refresh_after_commit = false;
    let report = cassie
        .midge
        .apply_document_write_batch_with_options(
            &table,
            vec![DocumentWriteOp::Put {
                id: "new-copy-row".into(),
                payload: serde_json::json!({"id":2,"k":1}),
            }],
            &options,
        )
        .expect("known acknowledged source commit");
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let controls = QueryExecutionControls::with_cancellation(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
        cancellation,
    );

    // Act
    cassie.finish_acknowledged_copy_report(&table, report, Some(&controls));

    // Assert
    assert!(cassie.runtime.data_epoch() > old_epoch);
    assert_eq!(
        cassie.runtime.data_epoch(),
        cassie.midge.data_epoch().expect("source epoch")
    );
    // The planner's row count moves with the commit, not with the finish.
    assert_eq!(
        cassie
            .catalog
            .get_cardinality_stats(&table)
            .map(|stats| stats.row_count),
        Some(2)
    );
    assert!(cassie
        .midge
        .get_cardinality_stats(&table)
        .expect("generation-fenced hint")
        .is_none());
    assert!(
        cassie.metrics()["cardinality"]["unavailable"]
            .as_u64()
            .expect("diagnostic")
            > 0
    );
    assert_eq!(cassie.health()["status"], "ok");
    for sql in queries {
        assert_eq!(count(&cassie, &session, sql), vec![vec![Value::Int64(2)]]);
    }
    assert_eq!(
        count(
            &cassie,
            &session,
            "SELECT id,k FROM copy_finish ORDER BY id"
        ),
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Int64(1)]
        ]
    );
    let generation = cassie
        .midge
        .collection_generation(&table)
        .expect("generation");
    assert!(cassie
        .midge
        .list_maintenance_debt()
        .expect("source debt")
        .iter()
        .any(|debt| {
            debt.collection == table
                && debt.artifact == "projection_hash"
                && debt.target_generation == generation
        }));
}

#[test]
fn should_acknowledge_copy_through_guarded_finishing() {
    // Arrange
    let (cassie, session, _) = fixture();
    let statement = CopyStatement {
        table: "copy_finish".into(),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    let affected = cassie
        .copy_from_csv_stdin(&session, &statement, b"2,1\n")
        .expect("acknowledged COPY");

    // Assert
    assert_eq!(affected, 1);
    assert_eq!(
        cassie.runtime.data_epoch(),
        cassie.midge.data_epoch().expect("source epoch")
    );
    assert_eq!(
        count(&cassie, &session, "SELECT COUNT(*) FROM copy_finish"),
        vec![vec![Value::Int64(2)]]
    );
}

/// Refs #2701.
#[test]
fn should_acknowledge_growth_copy_without_writing_planner_statistics() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.refresh_cardinality_stats(&table).expect("old hint");
    let statement = CopyStatement {
        table: "copy_finish".into(),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    let affected = cassie
        .copy_from_csv_stdin(&session, &statement, b"2,1\n3,1\n")
        .expect("acknowledged COPY");

    // Assert
    assert_eq!(affected, 2);
    assert_eq!(
        cassie
            .catalog
            .get_cardinality_stats(&table)
            .map(|stats| stats.row_count),
        Some(3)
    );
    assert!(cassie
        .midge
        .get_cardinality_stats(&table)
        .expect("generation-fenced hint")
        .is_none());
    assert_eq!(
        count(&cassie, &session, "SELECT COUNT(*) FROM copy_finish"),
        vec![vec![Value::Int64(3)]]
    );
}

/// Refs #2701.
#[test]
fn should_ignore_a_copy_receipt_for_a_retired_database_family() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.refresh_cardinality_stats(&table).expect("old hint");
    cassie
        .execute_sql(&session, "CREATE DATABASE retired_copy_source", vec![])
        .expect("other native family");
    let relation_id = cassie
        .catalog
        .collection_storage_id(&table)
        .expect("table identity");
    let generation = cassie
        .midge
        .collection_generation(&table)
        .expect("generation");
    let old_family = cassie
        .midge
        .database_family("retired_copy_source")
        .expect("old family")
        .id();
    let report = cassie_storage::adapter::DocumentWriteBatchReport {
        relation_id,
        row_delta: 12,
        collection_generation: Some(generation + 1),
        copy_source_family: Some(old_family),
        stats: crate::runtime::ProjectionWriteStats {
            row_puts: 12,
            ..crate::runtime::ProjectionWriteStats::default()
        },
        ..cassie_storage::adapter::DocumentWriteBatchReport::default()
    };

    // Act
    cassie.finish_acknowledged_copy_report(&table, report, None);

    // Assert
    assert_eq!(
        cassie
            .catalog
            .get_cardinality_stats(&table)
            .map(|stats| stats.row_count),
        Some(1)
    );
    assert_eq!(cassie.metrics()["cardinality"]["copy_refresh_submitted"], 0);
}

fn owner_snapshot(cassie: &Cassie, table: &str) -> serde_json::Value {
    serde_json::json!({
        "hint": cassie.catalog.get_cardinality_stats(table),
        "catalog_version": cassie.catalog.version(),
        "projection": cassie.midge.projection_metadata(table).expect("projection"),
        "hashes": cassie.midge.projection_hash_summary(table).expect("hashes"),
        "debt": cassie.midge.list_maintenance_debt().expect("debt"),
    })
}

#[test]
fn should_preserve_replacement_owner_metadata_when_finishing_a_retired_copy() {
    // Arrange
    let (cassie, session, table) = fixture();
    let mut options = cassie.buffered_document_write_options(&table);
    options.refresh_after_commit = false;
    let report = cassie
        .midge
        .apply_document_write_batch_with_options(
            &table,
            vec![DocumentWriteOp::Put {
                id: "retired-row".into(),
                payload: serde_json::json!({"id":2,"k":1}),
            }],
            &options,
        )
        .expect("old acknowledged source commit");
    let old_identity = report.relation_id;
    for sql in [
        "BEGIN",
        "DROP TABLE copy_finish",
        "CREATE TABLE copy_finish (id BIGINT PRIMARY KEY, k BIGINT)",
        "INSERT INTO copy_finish VALUES (9,1)",
        "COMMIT",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("replacement");
    }
    cassie
        .refresh_cardinality_stats(&table)
        .expect("replacement hint");
    let new_identity = cassie
        .midge
        .row_schema(&table)
        .expect("replacement descriptor")
        .relation_id;
    let before = owner_snapshot(&cassie, &table);

    // Act
    cassie.finish_acknowledged_copy_report(&table, report, None);

    // Assert
    assert_ne!(old_identity, new_identity);
    assert_eq!(owner_snapshot(&cassie, &table), before);
    assert_eq!(
        count(&cassie, &session, "SELECT id,k FROM copy_finish"),
        vec![vec![Value::Int64(9), Value::Int64(1)]]
    );
}

#[test]
fn should_publish_copy_without_a_durability_only_family_flush() {
    // Arrange
    let (cassie, admin, _) = fixture();
    cassie
        .execute_sql(&admin, "CREATE DATABASE copy_tenant", vec![])
        .expect("tenant database");
    let tenant = cassie.create_session("tester", Some("copy_tenant".into()));
    cassie
        .execute_sql(&tenant, "CREATE TABLE tenant_copy (id BIGINT)", vec![])
        .expect("tenant table");
    let statement = CopyStatement {
        table: "tenant_copy".into(),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };
    let expected = cassie
        .midge
        .database_family("copy_tenant")
        .expect("tenant family")
        .id();
    let default = cassie
        .midge
        .database_family(&cassie.default_database)
        .expect("default family")
        .id();
    let _ = cassie_storage::adapter::Midge::take_collection_flush_family_for_test();

    // Act
    let affected = cassie
        .copy_from_csv_stdin(&tenant, &statement, b"7\n")
        .expect("tenant COPY");
    let actual = cassie_storage::adapter::Midge::take_collection_flush_family_for_test();

    // Assert
    assert_eq!(affected, 1);
    assert_ne!(expected, default);
    assert_eq!(actual, None);
    assert_eq!(
        count(&cassie, &tenant, "SELECT id FROM tenant_copy"),
        vec![vec![Value::Int64(7)]]
    );
}

#[test]
fn should_refuse_copy_when_staged_rows_and_publication_do_not_fit() {
    // Arrange
    let (cassie, session, _) = fixture();
    cassie
        .execute_sql(
            &cassie.create_session("root", None),
            "CREATE EXTENSION vector",
            vec![],
        )
        .expect("install vector type");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE copy_memory (id BIGINT, embedding VECTOR(32))",
            vec![],
        )
        .expect("create target");
    let statement = CopyStatement {
        table: "copy_memory".into(),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 24 * 1_024,
            ..crate::config::CassieRuntimeLimits::default()
        },
        std::time::Instant::now(),
    );
    let scope = crate::midge::adapter::PublicationControlScope::enter(Some(&controls));
    let vector = format!("[{}0]", "0,".repeat(31));
    let mut payload = String::new();
    for id in 1..=16 {
        use std::fmt::Write;
        writeln!(payload, "{id},\"{vector}\"").expect("format row");
    }

    // Act
    let denied = cassie.copy_from_csv_stdin(&session, &statement, payload.as_bytes());
    let admitted =
        cassie.copy_from_csv_stdin(&session, &statement, format!("1,\"{vector}\"\n").as_bytes());
    drop(scope);

    // Assert
    assert_eq!(
        denied
            .expect_err("oversized staged batch")
            .descriptor()
            .sql_state,
        "54000"
    );
    assert_eq!(admitted.expect("fitting COPY on the same session"), 1);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(
        count(&cassie, &session, "SELECT COUNT(*) FROM copy_memory"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn should_finish_copy_publication_for_a_noncanonical_qualified_target() {
    // Arrange
    let (cassie, session, canonical) = fixture();
    let statement = CopyStatement {
        table: format!(
            "{}.PUBLIC.COPY_FINISH",
            cassie.default_database.to_ascii_uppercase()
        ),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };
    let previous_epoch = cassie.runtime.data_epoch();
    assert_ne!(statement.table, canonical);
    assert_eq!(
        count(&cassie, &session, "SELECT COUNT(*) FROM copy_finish"),
        vec![vec![Value::Int64(1)]]
    );

    // Act
    let copied = cassie
        .copy_from_csv_stdin(&session, &statement, b"2,1\n")
        .expect("fully qualified COPY");

    // Assert
    assert_eq!(copied, 1);
    assert!(cassie.runtime.data_epoch() > previous_epoch);
    assert_eq!(
        cassie.runtime.data_epoch(),
        cassie.midge.data_epoch().expect("published epoch")
    );
    assert_eq!(
        count(&cassie, &session, "SELECT COUNT(*) FROM copy_finish"),
        vec![vec![Value::Int64(2)]]
    );
}
