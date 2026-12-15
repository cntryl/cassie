use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;

pub(super) const FORWARD: &str = "
    SELECT DISTINCT p.id, p.code
    FROM chain_users AS u
    JOIN chain_memberships AS m ON m.user_id = u.id
    JOIN chain_group_roles AS g ON g.group_id = m.group_id
    JOIN chain_grants AS a ON a.role_id = g.role_id
    JOIN chain_permissions AS p ON p.id = a.permission_id
    WHERE u.id = 1
    ORDER BY p.id, p.code";

pub(super) const REVERSE: &str = "
    SELECT DISTINCT u.id, u.name
    FROM chain_permissions AS p
    JOIN chain_grants AS a ON a.permission_id = p.id
    JOIN chain_group_roles AS g ON g.role_id = a.role_id
    JOIN chain_memberships AS m ON m.group_id = g.group_id
    JOIN chain_users AS u ON u.id = m.user_id
    WHERE p.id = 101
    ORDER BY u.id, u.name";

pub(super) fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);

    for sql in [
        "CREATE TABLE chain_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        "CREATE TABLE chain_memberships (
            user_id INTEGER NOT NULL, group_id INTEGER NOT NULL, PRIMARY KEY (user_id, group_id))",
        "CREATE INDEX chain_membership_groups ON chain_memberships (group_id)",
        "CREATE TABLE chain_group_roles (
            group_id INTEGER NOT NULL, role_id INTEGER NOT NULL, PRIMARY KEY (group_id, role_id))",
        "CREATE INDEX chain_role_groups ON chain_group_roles (role_id)",
        r#"CREATE TABLE chain_permissions (id INTEGER PRIMARY KEY, code TEXT NOT NULL, "note""text" TEXT)"#,
        "CREATE TABLE chain_grants (
            role_id INTEGER NOT NULL, permission_id INTEGER NOT NULL,
            PRIMARY KEY (role_id, permission_id))",
        "CREATE INDEX chain_permission_roles ON chain_grants (permission_id)",
        "INSERT INTO chain_users VALUES (1, 'Ada'), (2, 'Bea'), (3, 'Cam')",
        "INSERT INTO chain_memberships VALUES (1, 10), (1, 20), (2, 10)",
        "INSERT INTO chain_group_roles VALUES (10, 30), (20, 40)",
        "INSERT INTO chain_permissions VALUES (101, 'read', 'reader'), (102, 'list', 'lister'), (103, 'admin', NULL)",
        "INSERT INTO chain_grants VALUES (30, 101), (40, 101), (40, 102)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_seek_both_directions_through_aliased_integer_join_chains() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let forward = cassie
        .execute_sql(&session, FORWARD, vec![])
        .expect("forward");
    let reverse = cassie
        .execute_sql(&session, REVERSE, vec![])
        .expect("reverse");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        forward.rows(),
        &[
            vec![Value::Int64(101), Value::String("read".into())],
            vec![Value::Int64(102), Value::String("list".into())],
        ]
    );
    assert_eq!(
        reverse.rows(),
        &[
            vec![Value::Int64(1), Value::String("Ada".into())],
            vec![Value::Int64(2), Value::String("Bea".into())],
        ]
    );
    assert!(after.index_seek_scans > before.index_seek_scans);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_skip_unrelated_grants_for_a_missing_or_empty_anchor() {
    // Arrange
    let (cassie, session) = fixture();
    let missing = FORWARD.replace("u.id = 1", "u.id = 999");
    let no_memberships = FORWARD.replace("u.id = 1", "u.id = 3");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let missing = cassie
        .execute_sql(&session, &missing, vec![])
        .expect("missing");
    let empty = cassie
        .execute_sql(&session, &no_memberships, vec![])
        .expect("empty");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    let expected: &[Vec<Value>] = &[];
    assert_eq!(missing.rows(), expected);
    assert_eq!(empty.rows(), expected);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_prune_indexed_dimensions_before_grouping_the_joined_facts() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE chain_facts (id INTEGER PRIMARY KEY, day_id INTEGER, region_id INTEGER, net INTEGER)",
        "CREATE TABLE chain_days (id INTEGER PRIMARY KEY, month_id INTEGER)",
        "CREATE TABLE chain_regions (id INTEGER PRIMARY KEY, label TEXT)",
        "INSERT INTO chain_facts VALUES
            (1, 10, 20, 5), (2, 11, 20, 7), (3, 10, 21, 17),
            (4, 12, 20, 8), (5, NULL, 20, 30), (6, 13, 20, 50)",
        "INSERT INTO chain_days VALUES (10, 4), (11, 6), (12, 7)",
        "INSERT INTO chain_regions VALUES (20, 'north'), (21, 'south')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("seed facts and dimensions");
    }
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    // A computed aggregate input keeps this report on the chain: the typed
    // star folds plain column inputs only.
    let report = cassie
        .execute_sql(
            &session,
            "SELECT r.label, SUM(f.net + 0)
             FROM chain_facts AS f
             JOIN chain_days AS d ON d.id = f.day_id
             JOIN chain_regions AS r ON r.id = f.region_id
             WHERE d.month_id BETWEEN 4 AND 6
             GROUP BY r.label ORDER BY r.label",
            vec![],
        )
        .expect("grouped report");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        report.rows(),
        &[
            vec![Value::String("north".into()), Value::Int64(12)],
            vec![Value::String("south".into()), Value::Int64(17)],
        ]
    );
    assert_eq!(after.collection_scan_rows - before.collection_scan_rows, 6);
    // Four distinct non-NULL days, then two regions for the accepted days.
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 6);
}

pub(super) fn indexed_facts_fixture() -> (Cassie, CassieSession) {
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE chain_indexed_facts (
            id INTEGER PRIMARY KEY, region_id INTEGER NOT NULL,
            day_id INTEGER NOT NULL, category_id INTEGER NOT NULL, net INTEGER NOT NULL)",
        "CREATE TABLE chain_categories (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "CREATE INDEX chain_fact_region_day ON chain_indexed_facts (region_id, day_id)",
        "INSERT INTO chain_categories VALUES (1, 'hardware'), (2, 'services')",
        "INSERT INTO chain_indexed_facts VALUES
            (1, 1, 9, 1, 101), (2, 1, 10, 1, 5), (3, 1, 10, 1, 7),
            (4, 1, 12, 2, 11), (5, 1, 13, 2, 103), (6, 2, 11, 1, 107)",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("seed indexed facts");
    }
    (cassie, session)
}

#[test]
fn should_read_only_the_composite_integer_range_in_an_aliased_grouped_join() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX chain_fact_region ON chain_indexed_facts (region_id)",
            vec![],
        )
        .expect("competing leading-key index");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT c.label, SUM(f.net)
             FROM chain_indexed_facts AS f
             JOIN chain_categories AS c ON c.id = f.category_id
             WHERE f.region_id = 1 AND f.day_id BETWEEN 10 AND 12
             GROUP BY c.label ORDER BY c.label",
            vec![],
        )
        .expect("category report");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("hardware".into()), Value::Int64(12)],
            vec![Value::String("services".into()), Value::Int64(11)],
        ]
    );
    assert_eq!(after.range_scans - before.range_scans, 1);
    assert_eq!(after.last_index_scan_rows, 3);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_read_only_the_nonunique_integer_prefix_in_an_aliased_grouped_join() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT c.label, SUM(f.net)
             FROM chain_indexed_facts AS f
             JOIN chain_categories AS c ON c.id = f.category_id
             WHERE f.region_id = 1
             GROUP BY c.label ORDER BY c.label",
            vec![],
        )
        .expect("region report");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("hardware".into()), Value::Int64(113)],
            vec![Value::String("services".into()), Value::Int64(114)],
        ]
    );
    assert_eq!(after.prefix_scans - before.prefix_scans, 1);
    assert_eq!(after.last_index_scan_rows, 5);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_keep_floating_sum_in_source_row_order_when_anchored_by_a_range() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE chain_float_facts (
            id INTEGER PRIMARY KEY, region_id INTEGER NOT NULL,
            day_id INTEGER NOT NULL, category_id INTEGER NOT NULL, amount FLOAT NOT NULL)",
        "CREATE TABLE chain_float_categories (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
        "INSERT INTO chain_float_categories VALUES (1, 'hardware')",
        "INSERT INTO chain_float_facts VALUES
            (1, 1, 10, 1, 1e20), (2, 1, 12, 1, -1e20), (3, 1, 11, 1, 1)",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("seed floats");
    }
    let query = "SELECT c.label, SUM(f.amount)
                 FROM chain_float_facts AS f
                 JOIN chain_float_categories AS c ON c.id = f.category_id
                 WHERE f.region_id = 1 AND f.day_id BETWEEN 10 AND 12
                 GROUP BY c.label ORDER BY c.label";
    let scanned = cassie
        .execute_sql(&session, query, vec![])
        .expect("source scan");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX chain_float_range ON chain_float_facts (region_id, day_id)",
            vec![],
        )
        .expect("publish composite index");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let indexed = cassie
        .execute_sql(&session, query, vec![])
        .expect("indexed source");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        scanned.rows(),
        &[vec![Value::String("hardware".into()), Value::Float64(1.0)]]
    );
    assert_eq!(indexed.rows(), scanned.rows());
    assert_eq!(after.range_scans - before.range_scans, 1);
    assert_eq!(after.last_index_scan_rows, 3);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_leave_sessionless_executor_calls_on_the_ordinary_join_path() {
    // Arrange
    let (cassie, _session) = fixture();
    let parsed = crate::sql::parse_statement(FORWARD).expect("aliased join");
    let bound = crate::sql::bind(parsed, &cassie.catalog).expect("bind aliased join");
    let logical = crate::planner::logical::plan(&bound).expect("logical plan");
    let plan = crate::planner::physical::build(logical);

    // Act
    let result = crate::executor::run(&cassie, plan, vec![]).expect("sessionless execution");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(101), Value::String("read".into())],
            vec![Value::Int64(102), Value::String("list".into())],
        ]
    );
    assert_ne!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
}

#[test]
fn should_preserve_exact_quoted_field_values_in_indexed_join_output() {
    // Arrange
    let (cassie, session) = fixture();
    let query = FORWARD.replace("p.code", r#"p."note""text""#);
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(&session, &query, vec![])
        .expect("quoted field join");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(101), Value::String("reader".into())],
            vec![Value::Int64(102), Value::String("lister".into())],
        ]
    );
    assert!(after.index_seek_scans > before.index_seek_scans);
}

#[test]
fn should_decline_a_scalar_index_published_after_the_statement_snapshot() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    let before = crate::midge::adapter::StatementDataRead::capture(
        &cassie.midge,
        &cassie.default_database,
        &controls,
    )
    .expect("pin statement before CREATE INDEX");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX chain_late_grants ON chain_grants (permission_id)",
            vec![],
        )
        .expect("publish index");
    let table = crate::catalog::canonical_relation_name("postgres", "public", "chain_grants");
    let index = cassie
        .catalog
        .list_query_indexes(&table)
        .iter()
        .find(|index| crate::catalog::local_name(&index.name) == "chain_late_grants")
        .cloned()
        .expect("published index");
    let relation_id = cassie
        .catalog
        .collection_storage_id(&table)
        .expect("relation identity");
    let after = crate::midge::adapter::StatementDataRead::capture(
        &cassie.midge,
        &cassie.default_database,
        &controls,
    )
    .expect("pin statement after CREATE INDEX");

    // Act
    let lookup = |owner| {
        let _scope = crate::midge::adapter::StatementReadScope::enter(Some(owner));
        cassie
            .midge
            .statement_scalar_index_locator(&index, relation_id, &controls.storage_request())
            .expect("validate the pinned index descriptor")
    };
    let absent = lookup(&before);
    let present = lookup(&after);

    // Assert
    assert_eq!(absent, None);
    assert!(present.is_some_and(|(relation, locator)| relation == relation_id && locator != 0));
}

#[test]
fn should_decline_prefix_proofs_based_on_newer_suffix_constraints() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE chain_pending (join_key INTEGER, suffix INTEGER)",
            vec![],
        )
        .expect("nullable suffix");
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    let pin = || {
        crate::midge::adapter::StatementDataRead::capture(
            &cassie.midge,
            &cassie.default_database,
            &controls,
        )
        .expect("pin statement")
    };
    let before = pin();
    cassie
        .execute_sql(
            &session,
            "ALTER TABLE chain_pending ALTER COLUMN suffix SET NOT NULL",
            vec![],
        )
        .expect("publish not-null suffix");
    let after = pin();
    let table = crate::catalog::canonical_relation_name("postgres", "public", "chain_pending");
    let relation_id = cassie
        .catalog
        .collection_storage_id(&table)
        .expect("relation identity");

    // Act
    let check = |owner, data_type| {
        let _scope = crate::midge::adapter::StatementReadScope::enter(Some(owner));
        cassie
            .midge
            .statement_scalar_join_schema_matches(
                &table,
                relation_id,
                [("join_key", data_type)],
                &[String::from("suffix")],
                &controls.storage_request(),
            )
            .expect("check field and suffix")
    };
    let nullable = check(&before, &crate::types::DataType::Int);
    let not_null = check(&after, &crate::types::DataType::Int);
    let wrong_type = check(&after, &crate::types::DataType::BigInt);

    // Assert
    assert!(!nullable);
    assert!(not_null);
    assert!(!wrong_type);
}

#[test]
fn should_probe_with_a_key_from_an_earlier_relation_than_the_last_matched() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX chain_grant_roles ON chain_grants (role_id)",
            vec![],
        )
        .expect("grant role index");
    let query = "SELECT m.user_id, a.permission_id
        FROM chain_group_roles AS g
        JOIN chain_memberships AS m ON m.group_id = g.group_id
        JOIN chain_grants AS a ON a.role_id = g.role_id
        WHERE g.group_id >= 10
        ORDER BY m.user_id, a.permission_id";

    // Act
    let result = cassie
        .execute_sql(&session, query, vec![])
        .expect("star-shaped chain");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(1), Value::Int64(101)],
            vec![Value::Int64(1), Value::Int64(101)],
            vec![Value::Int64(1), Value::Int64(102)],
            vec![Value::Int64(2), Value::Int64(101)],
        ]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
}

#[path = "chain/distinct_tests.rs"]
mod distinct;
