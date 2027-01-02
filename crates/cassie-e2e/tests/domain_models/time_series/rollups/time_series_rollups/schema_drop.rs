//! A cascaded schema drop takes the rollups and retention policies of the schema along.

use super::*;

const TABLE: &str = "schema_drop_events";

/// `s1` holds a rollup and a retention policy of a table in `public`.
fn create_maintained_schema(cassie: &Cassie, session: &cassie::app::CassieSession) {
    seed_events(cassie, session, TABLE);
    for sql in [
        "CREATE SCHEMA s1".to_owned(),
        format!(
            "CREATE ROLLUP s1.hourly ON public.{TABLE} USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum"
        ),
        format!(
            "CREATE RETENTION POLICY s1.keep ON public.{TABLE} USING event_at RETAIN FOR '1 day'"
        ),
    ] {
        cassie.execute_sql(session, &sql, vec![]).expect(&sql);
    }
}

/// How many rollups and retention policies the catalog lists.
fn maintained(cassie: &Cassie, session: &cassie::app::CassieSession) -> [usize; 2] {
    [
        "SELECT rollup_name FROM pg_catalog.pg_rollups",
        "SELECT policy_name FROM pg_catalog.pg_retention_policies",
    ]
    .map(|sql| {
        let listed = cassie.execute_sql(session, sql, vec![]).expect(sql);
        listed.rows().len()
    })
}

fn totals(cassie: &Cassie, session: &cassie::app::CassieSession) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, &hourly_query(TABLE), vec![])
        .expect("totals of the table")
        .rows()
        .to_vec()
}

/// Refs #2817
#[test]
fn should_drop_rollups_as_well_as_retention_policies_with_their_schema() {
    // Arrange
    use_local_storage();
    let _rollup_guard = ROLLUP_FAILPOINT_GUARD.lock().unwrap();
    let path = data_dir("rollup_schema_drop");
    let enforce = "ENFORCE RETENTION POLICY s1.keep AT '2026-03-01T00:00:00Z'";
    let cassie = Cassie::new_with_data_dir(&path).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    create_maintained_schema(&cassie, &session);
    let expected = totals(&cassie, &session);

    // Act
    let plain = cassie.execute_sql(&session, "DROP SCHEMA s1", vec![]);
    cassie
        .execute_sql(&session, "DROP SCHEMA s1 CASCADE", vec![])
        .expect("drop the schema");
    let listed = maintained(&cassie, &session);
    let enforced = cassie.execute_sql(&session, enforce, vec![]);
    let read = totals(&cassie, &session);
    drop(session);
    drop(cassie);
    let restarted = Cassie::new_with_data_dir(&path).unwrap();
    restarted.startup().unwrap();
    let session = restarted.create_session("tester", None);
    let listed_after_restart = maintained(&restarted, &session);
    let read_after_restart = totals(&restarted, &session);

    // Assert
    assert_eq!(expected.len(), 2);
    assert!(plain.is_err(), "{plain:?}");
    assert_eq!(listed, [0, 0]);
    assert!(enforced.is_err(), "{enforced:?}");
    assert_eq!(read, expected);
    assert_eq!(listed_after_restart, [0, 0]);
    assert_eq!(read_after_restart, expected);

    drop(session);
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2817
#[test]
fn should_drop_maintained_objects_of_a_schema_only_when_the_transaction_commits() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    create_maintained_schema(&cassie, &session);
    let expected = totals(&cassie, &session);
    let run = |sql: &str| {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    };

    // Act
    run("BEGIN");
    run("DROP SCHEMA s1 CASCADE");
    let dropped = maintained(&cassie, &session);
    let read_in_transaction = totals(&cassie, &session);
    run("ROLLBACK");
    let rolled_back = maintained(&cassie, &session);
    let read_after_rollback = totals(&cassie, &session);
    run("BEGIN");
    run("DROP SCHEMA s1 CASCADE");
    run("COMMIT");
    let committed = maintained(&cassie, &session);
    let read_after_commit = totals(&cassie, &session);

    // Assert
    assert_eq!(dropped, [0, 0]);
    assert_eq!(read_in_transaction, expected);
    assert_eq!(rolled_back, [1, 1]);
    assert_eq!(read_after_rollback, expected);
    assert_eq!(committed, [0, 0]);
    assert_eq!(read_after_commit, expected);
}

/// Refs #2817
#[test]
fn should_drop_a_materialized_projection_with_its_schema() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    seed_events(&cassie, &session, TABLE);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).expect(sql);
    run("CREATE SCHEMA s1");
    run(&format!(
        "CREATE MATERIALIZED PROJECTION s1.projected AS SELECT tenant, amount FROM public.{TABLE}"
    ));
    let list = "SELECT projection_name FROM pg_catalog.pg_materialized_projections";
    let before = run(list).rows().len();

    // Act
    run("DROP SCHEMA s1 CASCADE");
    let after = run(list).rows().len();

    // Assert
    assert_eq!(before, 1);
    assert_eq!(after, 0);
}
