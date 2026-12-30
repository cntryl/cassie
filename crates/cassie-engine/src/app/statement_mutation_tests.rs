//! Retired post-commit work must not mutate a replacement collection.

use super::{Cassie, CommittedCollection, CommittedWriteBatch};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

#[derive(Debug, PartialEq)]
struct MaintenanceSnapshot {
    projection: serde_json::Value,
    hashes: serde_json::Value,
    debt: serde_json::Value,
}

fn maintenance_snapshot(cassie: &Cassie, target: &str) -> MaintenanceSnapshot {
    MaintenanceSnapshot {
        projection: serde_json::to_value(
            cassie
                .midge
                .projection_metadata(target)
                .expect("projection metadata"),
        )
        .expect("projection value"),
        hashes: serde_json::to_value(
            cassie
                .midge
                .projection_hash_summary(target)
                .expect("hash metadata"),
        )
        .expect("hash value"),
        debt: serde_json::to_value(
            cassie
                .midge
                .list_maintenance_debt()
                .expect("maintenance debt"),
        )
        .expect("debt value"),
    }
}

#[test]
fn should_skip_retired_batch_maintenance_after_a_same_generation_replacement() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE maintenance_recreated (payload TEXT)",
        "INSERT INTO maintenance_recreated VALUES ('old')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("old target");
    }
    let target = crate::catalog::canonical_relation_name(
        &cassie.default_database,
        crate::catalog::DEFAULT_SCHEMA,
        "maintenance_recreated",
    );
    let old_id = cassie
        .midge
        .row_schema(&target)
        .expect("old descriptor")
        .relation_id;
    let old_generation = cassie
        .midge
        .collection_generation(&target)
        .expect("old generation");
    let delayed = CommittedWriteBatch {
        copy_finish: false,
        replayable_local_buffered: false,
        changed_collections: vec![CommittedCollection {
            collection: target.clone(),
            relation_id: old_id,
            generation: Some(old_generation),
            copy_source_family: None,
            row_delta: i64::MAX,
            changed_ids: vec!["retired-row".into()],
            rollup_changes: cassie_storage::adapter::documents::RollupSourceChangeReport::default(),
        }],
    };
    for sql in [
        "BEGIN",
        "DROP TABLE maintenance_recreated",
        "CREATE TABLE maintenance_recreated (payload TEXT)",
        "INSERT INTO maintenance_recreated VALUES ('new')",
        "COMMIT",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("replacement");
    }
    let new_id = cassie
        .midge
        .row_schema(&target)
        .expect("new descriptor")
        .relation_id;
    let before = maintenance_snapshot(&cassie, &target);

    // Act
    cassie.finish_staged_write_batches(delayed, None);

    // Assert
    assert!(old_id > 0 && new_id > 0);
    assert_ne!(old_id, new_id);
    assert_eq!(
        cassie
            .midge
            .collection_generation(&target)
            .expect("new generation"),
        old_generation,
        "generation equality cannot authorize retired work"
    );
    let after = maintenance_snapshot(&cassie, &target);
    assert_eq!(after.projection, before.projection);
    assert_eq!(after.hashes, before.hashes);
    assert_eq!(after.debt, before.debt);
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT payload FROM maintenance_recreated",
            vec![],
        )
        .expect("replacement rows");
    assert_eq!(rows.rows(), &[vec![Value::String("new".into())]]);
}

#[test]
fn should_release_conflict_write_memory_when_commit_admission_fails() {
    // Arrange
    let allowance = 128 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = allowance;
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(allowance);
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let execute = |sql| {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("execute SQL")
    };
    execute("CREATE TABLE commit_admission (id INT PRIMARY KEY, note TEXT)");
    execute("BEGIN");
    execute("SAVEPOINT clean");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO commit_admission VALUES (1, $1) ON CONFLICT (id) DO NOTHING",
            vec![Value::String("x".repeat(8 * 1024))],
        )
        .expect("stage a fitting write");
    execute("SAVEPOINT retained");
    let live = || {
        usize::try_from(
            cassie.metrics()["query"]["shared_current_accounted_memory_bytes"]
                .as_u64()
                .expect("live accounting"),
        )
        .expect("accounted bytes fit in usize")
    };
    let retained = live();
    let competitor = cassie.runtime.query_controls(std::time::Instant::now());
    let pressure = competitor
        .reserve_query_memory(allowance - retained - 4096)
        .expect("reserve all but 4 KiB of publication headroom");

    // Act
    let rejected = cassie.commit_transaction(&session);
    drop(pressure);
    let released = live();
    let idle_after_error = session.transaction_status();
    let before_reuse = execute("SELECT id FROM commit_admission");
    execute("INSERT INTO commit_admission VALUES (2, 'reused')");
    let after_reuse = execute("SELECT id FROM commit_admission");

    // Assert
    assert_eq!(
        rejected
            .expect_err("commit cannot fit row encoding")
            .descriptor()
            .sql_state,
        "54000"
    );
    assert_eq!(released, 0);
    assert_eq!(idle_after_error, "idle");
    assert_eq!(before_reuse.rows(), &[] as &[Vec<Value>]);
    assert_eq!(after_reuse.rows(), &[vec![Value::Int64(2)]]);
}

#[test]
fn should_move_the_row_count_hint_with_committed_sql_writes() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let target = crate::catalog::canonical_relation_name(
        &cassie.default_database,
        crate::catalog::DEFAULT_SCHEMA,
        "counted_rows",
    );
    let rows = |cassie: &Cassie| {
        cassie
            .catalog
            .get_cardinality_stats(&target)
            .filter(|stats| stats.hydrated)
            .map(|stats| stats.row_count)
    };

    // Act
    let mut counts = Vec::new();
    for sql in [
        "CREATE TABLE counted_rows (id INTEGER PRIMARY KEY, label TEXT)",
        "INSERT INTO counted_rows VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        "BEGIN",
        "INSERT INTO counted_rows VALUES (4, 'd')",
        "DELETE FROM counted_rows WHERE id = 1",
        "INSERT INTO counted_rows VALUES (5, 'e')",
        "COMMIT",
        "BEGIN",
        "INSERT INTO counted_rows VALUES (6, 'f')",
        "ROLLBACK",
        "UPDATE counted_rows SET label = 'z'",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("write");
        counts.push(rows(&cassie));
    }

    // Assert
    let some = |count: u64| Some(count);
    assert_eq!(
        counts,
        [
            some(0),
            some(3),
            some(3),
            some(3),
            some(3),
            some(3),
            some(4),
            some(4),
            some(4),
            some(4),
            some(4),
        ]
    );
}
