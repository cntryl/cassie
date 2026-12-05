//! Catalog and session ownership when READ COMMITTED row admission resumes.

use super::*;

const READ_COUNTER: &str = "SELECT n FROM rc_wait_semantics";

#[test]
fn should_reject_a_waiting_delete_when_a_descendant_gains_a_cascade() {
    // Arrange
    let setup = [
        "CREATE TABLE wait_fk_parent (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE wait_fk_child (id INT PRIMARY KEY, parent_id INT, FOREIGN KEY (parent_id) REFERENCES wait_fk_parent(id) ON DELETE CASCADE)",
        "INSERT INTO wait_fk_parent VALUES (1, 0)",
        "INSERT INTO wait_fk_child VALUES (2, 1)",
        "BEGIN",
        "UPDATE wait_fk_parent SET n = 1 WHERE id = 1",
        "CREATE TABLE wait_fk_grandchild (id INT PRIMARY KEY, child_id INT, FOREIGN KEY (child_id) REFERENCES wait_fk_child(id) ON DELETE CASCADE)",
        "INSERT INTO wait_fk_grandchild VALUES (3, 2)",
        "SET LOCAL statement_timeout = '3000'",
    ];

    // Act
    let (cassie, owner, deleted) =
        run_blocked_update_result(&setup, "DELETE FROM wait_fk_parent WHERE id = 1");
    let grandchild = cassie
        .execute_sql(&owner, "SELECT id FROM wait_fk_grandchild", vec![])
        .expect("read the published grandchild");

    // Assert
    assert_eq!(
        deleted
            .expect_err("new reachable cascade")
            .descriptor()
            .sql_state,
        "40001"
    );
    assert_eq!(grandchild.rows(), &[vec![Value::Int64(3)]]);
}

#[test]
fn should_allow_a_waiting_update_outside_the_new_foreign_key_columns() {
    // Arrange
    let setup = [
        "CREATE TABLE wait_fk_parent (id INT PRIMARY KEY, n INT)",
        "INSERT INTO wait_fk_parent VALUES (1, 0)",
        "BEGIN",
        "UPDATE wait_fk_parent SET n = n + 1 WHERE id = 1",
        "CREATE TABLE wait_fk_child (id INT PRIMARY KEY, parent_id INT, FOREIGN KEY (parent_id) REFERENCES wait_fk_parent(id) ON UPDATE CASCADE)",
        "INSERT INTO wait_fk_child VALUES (2, 1)",
        "SET LOCAL statement_timeout = '3000'",
    ];

    // Act
    let (cassie, owner, updated) = run_blocked_update_result(
        &setup,
        "UPDATE wait_fk_parent SET n = n + 1 WHERE id = 1 RETURNING n",
    );
    let child = cassie
        .execute_sql(&owner, "SELECT parent_id FROM wait_fk_child", vec![])
        .expect("read the published child");

    // Assert
    assert_eq!(
        updated
            .expect("only an untouched column is referenced")
            .rows(),
        &[vec![Value::Int64(2)]]
    );
    assert_eq!(child.rows(), &[vec![Value::Int64(1)]]);
}

fn owner_fixture(ddl: &str, update: &'static str) -> (QueryResult, CassieError) {
    let (cassie, owner, updated) = run_blocked_update_result(
        &[
            "CREATE TABLE rc_wait_semantics (id INT PRIMARY KEY, n INT DEFAULT 2)",
            "INSERT INTO rc_wait_semantics VALUES (1, 0)",
            "BEGIN",
            "UPDATE rc_wait_semantics SET n = n + 1 WHERE id = 1",
            ddl,
            "SET LOCAL statement_timeout = '3000'",
        ],
        update,
    );
    let row = cassie
        .execute_sql(&owner, READ_COUNTER, vec![])
        .expect("read the old owner's update");
    (
        row,
        updated.expect_err("waiter cannot verify its old catalog bindings"),
    )
}

#[test]
fn should_reject_a_nested_modifying_cte_when_its_outer_relation_changes() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_nested_target (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE rc_nested_source (n INT)",
        "INSERT INTO rc_nested_target VALUES (1, 0)",
        "INSERT INTO rc_nested_source VALUES (4)",
        "BEGIN",
        "UPDATE rc_nested_target SET n = 1 WHERE id = 1",
        "ALTER TABLE rc_nested_source ADD COLUMN added INT",
        "SET LOCAL statement_timeout = '3000'",
    ];
    let update = "WITH changed AS (UPDATE rc_nested_target SET n = 2 WHERE id = 1 RETURNING id)
        SELECT changed.id, s.* FROM changed CROSS JOIN rc_nested_source AS s";

    // Act
    let (cassie, owner, result) = run_blocked_update_result(&setup, update);
    let visible = cassie
        .execute_sql(&owner, "SELECT n FROM rc_nested_target", vec![])
        .expect("read the old owner's update");

    // Assert
    assert_eq!(
        result
            .expect_err("the containing SELECT has a stale source binding")
            .descriptor()
            .sql_state,
        "40001"
    );
    assert_eq!(visible.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_reject_a_deferred_catalog_function_after_publication_across_a_row_wait() {
    // Arrange
    let ddl = "CREATE TABLE unrelated_during_catalog_function (id INT)";
    let update = "UPDATE rc_wait_semantics SET n = CASE
        WHEN has_table_privilege('rc_wait_semantics', 'SELECT') THEN 41 ELSE 42 END
        WHERE id = 1";

    // Act
    let (row, rejection) = owner_fixture(ddl, update);

    // Assert
    assert_eq!(rejection.descriptor().sql_state, "40001");
    assert_eq!(row.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_reject_the_new_target_default_when_an_update_already_waited_on_its_row() {
    // Arrange
    let ddl = "ALTER TABLE rc_wait_semantics ALTER COLUMN n SET DEFAULT 8";
    let update = "UPDATE rc_wait_semantics SET n = DEFAULT WHERE id = 1";

    // Act
    let (row, rejection) = owner_fixture(ddl, update);

    // Assert
    assert_eq!(rejection.descriptor().sql_state, "40001");
    assert_eq!(row.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_reject_omitted_column_defaults_after_a_waiting_merge_loses_its_target_constraints() {
    // Arrange
    let ddl = "ALTER TABLE rc_wait_semantics ALTER COLUMN n SET DEFAULT 8";
    let merge = "MERGE INTO rc_wait_semantics t USING (VALUES (1), (2)) s(id)
        ON t.id = s.id
        WHEN MATCHED THEN UPDATE SET n = t.n + 1
        WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id)";

    // Act
    let (rows, rejection) = owner_fixture(ddl, merge);

    // Assert
    assert_eq!(rejection.descriptor().sql_state, "40001");
    assert_eq!(rows.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_preserve_catalog_serialization_failure_from_a_waiting_call_body() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_wait_semantics (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_wait_semantics VALUES (1, 0)",
        r#"CREATE PROCEDURE rc_wait_call() AS "UPDATE rc_wait_semantics SET n = 50 WHERE id = 1""#,
        "BEGIN",
        "UPDATE rc_wait_semantics SET n = n + 1 WHERE id = 1",
        "CREATE TABLE unrelated_during_call (id INT)",
        "SET LOCAL statement_timeout = '3000'",
    ];

    // Act
    let (cassie, owner, result) = run_blocked_sql_result(&setup, "CALL rc_wait_call()", false);
    let row = cassie
        .execute_sql(&owner, READ_COUNTER, vec![])
        .expect("read the old owner's update");

    // Assert
    assert_eq!(
        result
            .expect_err("CALL body conflicted")
            .descriptor()
            .sql_state,
        "40001"
    );
    assert_eq!(row.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_leave_a_retired_waiter_without_row_claims_after_its_blocker_commits() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let owner = cassie.create_session("owner", None);
    for sql in [
        "CREATE TABLE rc_wait_semantics (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_wait_semantics VALUES (1, 0)",
        "BEGIN",
        "UPDATE rc_wait_semantics SET n = 1 WHERE id = 1",
    ] {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    }
    let waiter = cassie.create_session("waiter", None);
    cassie
        .execute_sql(&waiter, "BEGIN", vec![])
        .expect("begin waiter");
    let retired_owner = waiter.transaction_unique_owner_id();
    let (wait_reached, boundary) = std::sync::mpsc::channel();
    let _observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();
    let worker_session = waiter.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie.execute_sql(
            &worker_session,
            "UPDATE rc_wait_semantics SET n = 9 WHERE id = 1",
            vec![],
        )
    });
    let worker = wait_for_row_or_cleanup(&boundary, &cassie, &owner, worker, None);
    cassie
        .execute_sql(&waiter, "ROLLBACK", vec![])
        .expect("retire waiter");
    cassie
        .execute_sql(&waiter, "BEGIN", vec![])
        .expect("replace waiter");
    cassie
        .execute_sql(&owner, "COMMIT", vec![])
        .expect("finish owner");
    let updated = worker.join().expect("waiter worker");
    let row = cassie
        .execute_sql(&waiter, READ_COUNTER, vec![])
        .expect("read under the replacement transaction");

    // Assert
    assert!(updated.is_err());
    assert!(cassie
        .transaction_unique_waits
        .snapshot_owner_rows(retired_owner)
        .is_empty());
    assert_eq!(row.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_keep_schema_debt_visible_to_row_waiters() {
    // Arrange
    use crate::catalog::{Catalog, MaintenanceDebtMeta};
    let catalog = Catalog::new();
    let schema_journal = MaintenanceDebtMeta::add_column_backfill_artifact("added");

    // Act
    let revisions = [
        "rollup",
        "materialized_projection",
        &schema_journal,
        "unknown",
    ]
    .map(|artifact| {
        let start = catalog.binding_revision();
        let broad_start = catalog.version();
        catalog.register_maintenance_debt(MaintenanceDebtMeta::new(
            "rc_wait_semantics",
            artifact,
            1,
            1,
            None,
        ));
        let registered = catalog.binding_revision() - start;
        catalog.unregister_maintenance_debt("rc_wait_semantics", artifact);
        let unregistered = catalog.binding_revision() - start - registered;
        (registered, unregistered, catalog.version() - broad_start)
    });

    // Assert
    assert_eq!(revisions, [(0, 0, 2), (0, 0, 2), (1, 1, 2), (1, 1, 2)]);
}

const STALE_PROJECTION_SOURCE: &str = "rc_stale_projection_source";
const STALE_PROJECTION: &str = "rc_stale_projection";

fn stale_projection_fixture(started: bool) -> Cassie {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    if started {
        cassie.startup().expect("startup");
    }
    let session = cassie.create_session("owner", None);
    for sql in [
        "CREATE TABLE rc_stale_projection_source (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_stale_projection_source VALUES (1, 0)",
        "CREATE MATERIALIZED PROJECTION rc_stale_projection AS SELECT id, n FROM rc_stale_projection_source",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let persisted = cassie
        .midge
        .projection_metadata(STALE_PROJECTION)
        .expect("read durable projection")
        .expect("stored materialized projection");
    let sources = persisted
        .materialized
        .expect("stored projection definition")
        .source_collections;
    let source = cassie
        .midge
        .canonical_collection_name(STALE_PROJECTION_SOURCE);
    assert_eq!(
        sources
            .iter()
            .map(|name| cassie.midge.canonical_collection_name(name))
            .collect::<Vec<_>>(),
        [source],
        "persist exactly the intended source in either catalog mode"
    );
    cassie
}

#[test]
fn should_advance_binding_revision_only_for_the_first_projection_stale_mark() {
    // Arrange
    for started in [false, true] {
        let cassie = stale_projection_fixture(started);
        let read_projection = || {
            cassie
                .catalog
                .get_materialized_projection(STALE_PROJECTION)
                .expect("materialized projection")
        };
        let initial = read_projection();
        let initial_revision = cassie.catalog.binding_revision();

        // Act
        crate::executor::mark_source_projections_stale_external(&cassie, STALE_PROJECTION_SOURCE)
            .expect("first stale mark");
        let stale = read_projection();
        let stale_revision = cassie.catalog.binding_revision();
        let stale_version = cassie.catalog.version();
        crate::executor::mark_source_projections_stale_external(&cassie, STALE_PROJECTION_SOURCE)
            .expect("repeat stale mark");
        let repeated = read_projection();

        // Assert
        assert_eq!(
            initial.freshness,
            crate::catalog::ProjectionFreshness::Fresh
        );
        assert_eq!(stale.freshness, crate::catalog::ProjectionFreshness::Stale);
        assert_eq!(repeated.freshness, stale.freshness);
        assert_eq!(
            repeated.active_output_collection(),
            initial.active_output_collection()
        );
        assert_eq!(repeated.lag, stale.lag + 1);
        assert!(stale_revision > initial_revision);
        assert_eq!(cassie.catalog.binding_revision(), stale_revision);
        assert!(cassie.catalog.version() > stale_version);
    }
}

#[test]
fn should_preserve_a_newer_projection_route_after_the_stale_mark_commits() {
    // Arrange
    let cassie = stale_projection_fixture(false);
    let source = cassie
        .midge
        .canonical_collection_name(STALE_PROJECTION_SOURCE);
    crate::executor::mark_source_projections_stale_external(&cassie, &source)
        .expect("first stale mark");
    let (prior, updated) = cassie
        .midge
        .persist_materialized_projection_stale_mark(STALE_PROJECTION, &source)
        .expect("commit stale mark")
        .expect("the source feeds this projection");
    let live_name = cassie
        .catalog
        .get_materialized_projection(STALE_PROJECTION)
        .expect("live projection")
        .collection;
    let mut newer = prior.clone();
    // A generic publisher keeps the unscoped live name while the adapter
    // canonicalizes the collection for its native record.
    newer.collection.clone_from(&live_name);
    let active = newer.active_version.as_ref().expect("active version");
    let newer_output = "rc_newer_projection_output";
    newer
        .versions
        .iter_mut()
        .find(|version| version.version_id == *active)
        .expect("active version metadata")
        .output_collection = newer_output.to_owned();
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    cassie
        .midge
        .put_projection_metadata(&newer)
        .expect("commit newer route");
    cassie.catalog.register_projection_metadata(newer);
    let revision = cassie.catalog.binding_revision();

    // Act
    cassie
        .catalog
        .publish_materialized_projection_stale_mark(&live_name, prior, updated, &controls);
    let published = cassie
        .catalog
        .get_materialized_projection(STALE_PROJECTION)
        .expect("newer projection");
    let durable = cassie
        .midge
        .projection_metadata(STALE_PROJECTION)
        .expect("read native metadata")
        .expect("native projection");

    // Assert
    assert_eq!(published.active_output_collection(), Some(newer_output));
    assert_eq!(durable.active_output_collection(), Some(newer_output));
    assert!(cassie.catalog.binding_revision() > revision);
}

#[test]
fn should_ignore_another_databases_same_named_projection_source() {
    // Arrange
    let cassie = stale_projection_fixture(false);
    let other_source = crate::catalog::canonical_relation_name(
        "other_database",
        crate::catalog::DEFAULT_SCHEMA,
        STALE_PROJECTION_SOURCE,
    );

    // Act
    let result = cassie
        .midge
        .persist_materialized_projection_stale_mark(STALE_PROJECTION, &other_source)
        .expect("check the other database's source identity");

    // Assert
    assert!(result.is_none());
    let stored = cassie
        .midge
        .projection_metadata(STALE_PROJECTION)
        .expect("read native metadata")
        .expect("stored materialized projection");
    assert_eq!(stored.freshness, crate::catalog::ProjectionFreshness::Fresh);
}
