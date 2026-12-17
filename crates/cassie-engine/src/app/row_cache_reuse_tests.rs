//! A repeated indexed join reads its rows through the row cache and returns
//! the same rows, its index probes through the index probe cache, and a
//! write between runs is visible to the next run.
use cassie_bench_support::application_statements::{SCHEMA, STATEMENTS};

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;

fn statement(name: &str) -> &'static str {
    STATEMENTS
        .iter()
        .find(|(query, _)| *query == name)
        .map(|(_, sql)| *sql)
        .expect("workload statement")
}

fn fixture() -> (Cassie, CassieSession) {
    // Every run executes: the result cache would answer repeats without reading rows.
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for ddl in SCHEMA.iter().filter(|ddl| ddl.contains("rbac_")) {
        cassie.execute_sql(&session, ddl, vec![]).expect("schema");
    }
    for sql in [
        "INSERT INTO rbac_users VALUES (1, 'ada'), (2, 'bob'), (3, 'cy')",
        "INSERT INTO rbac_groups VALUES (1, 'ops'), (2, 'dev')",
        "INSERT INTO rbac_roles VALUES (1, 'admin')",
        "INSERT INTO rbac_permissions VALUES (1, 'read')",
        "INSERT INTO rbac_memberships VALUES (1, 1), (2, 1), (3, 2)",
        "INSERT INTO rbac_group_roles VALUES (1, 1), (2, 1)",
        "INSERT INTO rbac_role_permissions VALUES (1, 1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("rows");
    }
    (cassie, session)
}

fn names(cassie: &Cassie, session: &CassieSession) -> Vec<Value> {
    let result = cassie
        .execute_sql(session, statement("users_with_permission"), vec![])
        .expect("query");
    result.rows().iter().map(|row| row[1].clone()).collect()
}

#[test]
fn should_serve_a_repeated_indexed_join_from_the_row_cache() {
    // Arrange
    let (cassie, session) = fixture();
    let first = names(&cassie, &session);
    let before = cassie.midge.row_cache_metrics().hits;

    // Act
    let second = names(&cassie, &session);

    // Assert
    assert_eq!(second, first);
    assert_eq!(first.len(), 3);
    assert!(cassie.midge.row_cache_metrics().hits > before);
}

#[test]
fn should_read_a_renamed_user_after_a_cached_run() {
    // Arrange
    let (cassie, session) = fixture();
    let _ = names(&cassie, &session);
    let _ = names(&cassie, &session);
    cassie
        .execute_sql(
            &session,
            "UPDATE rbac_users SET name = 'bea' WHERE id = 2",
            vec![],
        )
        .expect("rename");

    // Act
    let after = names(&cassie, &session);

    // Assert
    assert_eq!(
        after,
        vec![
            Value::String("ada".into()),
            Value::String("bea".into()),
            Value::String("cy".into())
        ]
    );
}

#[test]
fn should_serve_repeated_join_probes_from_the_index_probe_cache() {
    // Arrange
    let (cassie, session) = fixture();
    let first = names(&cassie, &session);
    let before = cassie.midge.index_probe_cache_metrics().hits;

    // Act
    let second = names(&cassie, &session);

    // Assert
    assert_eq!(second, first);
    assert!(cassie.midge.index_probe_cache_metrics().hits > before);
}

#[test]
fn should_read_a_new_membership_after_cached_probes() {
    // Arrange
    let (cassie, session) = fixture();
    let _ = names(&cassie, &session);
    let _ = names(&cassie, &session);
    cassie
        .execute_sql(&session, "INSERT INTO rbac_users VALUES (4, 'dee')", vec![])
        .expect("user");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO rbac_memberships VALUES (4, 2)",
            vec![],
        )
        .expect("membership");
    cassie
        .execute_sql(
            &session,
            "DELETE FROM rbac_memberships WHERE user_id = 1",
            vec![],
        )
        .expect("removed membership");

    // Act
    let after = names(&cassie, &session);

    // Assert
    assert_eq!(
        after,
        vec![
            Value::String("bob".into()),
            Value::String("cy".into()),
            Value::String("dee".into())
        ]
    );
}

#[test]
fn should_read_the_rebuilt_index_after_cached_probes() {
    // Arrange
    let (cassie, session) = fixture();
    let _ = names(&cassie, &session);
    let _ = names(&cassie, &session);
    for sql in [
        "DROP INDEX rbac_memberships_group_idx",
        "INSERT INTO rbac_memberships VALUES (2, 2)",
        "CREATE INDEX rbac_memberships_group_idx ON rbac_memberships (group_id)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("rebuild");
    }

    // Act
    let after = names(&cassie, &session);

    // Assert
    assert_eq!(
        after,
        vec![
            Value::String("ada".into()),
            Value::String("bob".into()),
            Value::String("cy".into())
        ]
    );
}
