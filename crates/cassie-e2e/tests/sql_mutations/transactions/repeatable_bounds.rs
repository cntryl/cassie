//! Selected REPEATABLE READ first-committer-wins and retained-history resource bounds.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;

use crate::support_sql_fixture::sql_fixture;

fn start_rr_writer(fixture: &crate::support_sql_fixture::SqlFixture) -> CassieSession {
    let writer = fixture.cassie.create_session("tester", None);
    for sql in [
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
        "SELECT id, v FROM rr_fcw_rows ORDER BY id",
    ] {
        fixture
            .cassie
            .execute_sql(&writer, sql, Vec::new())
            .expect("retained view");
    }
    writer
}

fn is_serialization_failure(error: &CassieError) -> bool {
    matches!(
        error,
        CassieError::Transaction {
            kind: TransactionErrorKind::SerializationFailure,
            ..
        }
    )
}

fn first_committer_wins_fixture() -> crate::support_sql_fixture::SqlFixture {
    sql_fixture(
        "rr-first-committer-wins",
        &[
            "CREATE TABLE rr_fcw_rows (id INT PRIMARY KEY, v INT)",
            "INSERT INTO rr_fcw_rows VALUES (1, 1), (2, 2)",
        ],
    )
}

#[test]
fn should_reject_repeatable_update_of_a_row_changed_after_the_retained_view() {
    // Arrange
    let fixture = first_committer_wins_fixture();
    let writer = start_rr_writer(&fixture);
    fixture
        .execute("UPDATE rr_fcw_rows SET v = 10 WHERE id = 1")
        .expect("competing commit");

    // Act
    let update = fixture
        .cassie
        .execute_sql(
            &writer,
            "UPDATE rr_fcw_rows SET v = 99 WHERE id = 1",
            Vec::new(),
        )
        .and_then(|_| fixture.cassie.execute_sql(&writer, "COMMIT", Vec::new()));
    let _ = fixture.cassie.execute_sql(&writer, "ROLLBACK", Vec::new());
    let visible = fixture.rows("SELECT id, v FROM rr_fcw_rows ORDER BY id");

    // Assert
    assert!(
        update.as_ref().is_err_and(is_serialization_failure),
        "a stale RR update must fail with 40001"
    );
    assert_eq!(
        visible,
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(2)]
        ]
    );
}

#[test]
fn should_reject_repeatable_delete_of_a_row_changed_after_the_retained_view() {
    // Arrange
    let fixture = first_committer_wins_fixture();
    let writer = start_rr_writer(&fixture);
    fixture
        .execute("UPDATE rr_fcw_rows SET v = 10 WHERE id = 1")
        .expect("competing commit");

    // Act
    let delete = fixture
        .cassie
        .execute_sql(&writer, "DELETE FROM rr_fcw_rows WHERE id = 1", Vec::new())
        .and_then(|_| fixture.cassie.execute_sql(&writer, "COMMIT", Vec::new()));
    let _ = fixture.cassie.execute_sql(&writer, "ROLLBACK", Vec::new());
    let visible = fixture.rows("SELECT id, v FROM rr_fcw_rows ORDER BY id");

    // Assert
    assert!(
        delete.as_ref().is_err_and(is_serialization_failure),
        "a stale RR delete must fail with 40001"
    );
    assert_eq!(
        visible,
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(2)]
        ]
    );
}

#[test]
fn should_reject_repeatable_update_of_a_row_deleted_after_the_retained_view() {
    // Arrange
    let fixture = first_committer_wins_fixture();
    let writer = start_rr_writer(&fixture);
    fixture
        .execute("DELETE FROM rr_fcw_rows WHERE id = 1")
        .expect("competing delete");

    // Act
    let update = fixture
        .cassie
        .execute_sql(
            &writer,
            "UPDATE rr_fcw_rows SET v = 99 WHERE id = 1",
            Vec::new(),
        )
        .and_then(|_| fixture.cassie.execute_sql(&writer, "COMMIT", Vec::new()));
    let _ = fixture.cassie.execute_sql(&writer, "ROLLBACK", Vec::new());
    let visible = fixture.rows("SELECT id, v FROM rr_fcw_rows ORDER BY id");

    // Assert
    assert!(
        update.as_ref().is_err_and(is_serialization_failure),
        "updating a row deleted since the retained view must fail with 40001"
    );
    assert_eq!(visible, vec![vec![Value::Int64(2), Value::Int64(2)]]);
}

#[test]
fn should_reject_repeatable_delete_of_a_row_deleted_after_the_retained_view() {
    // Arrange
    let fixture = first_committer_wins_fixture();
    let writer = start_rr_writer(&fixture);
    fixture
        .execute("DELETE FROM rr_fcw_rows WHERE id = 1")
        .expect("competing delete");

    // Act
    let delete = fixture
        .cassie
        .execute_sql(&writer, "DELETE FROM rr_fcw_rows WHERE id = 1", Vec::new())
        .and_then(|_| fixture.cassie.execute_sql(&writer, "COMMIT", Vec::new()));
    let _ = fixture.cassie.execute_sql(&writer, "ROLLBACK", Vec::new());
    let visible = fixture.rows("SELECT id, v FROM rr_fcw_rows ORDER BY id");

    // Assert
    assert!(
        delete.as_ref().is_err_and(is_serialization_failure),
        "deleting a row deleted since the retained view must fail with 40001"
    );
    assert_eq!(visible, vec![vec![Value::Int64(2), Value::Int64(2)]]);
}

#[test]
fn should_allow_repeatable_delete_of_an_unchanged_row() {
    // Arrange
    let fixture = first_committer_wins_fixture();
    let writer = start_rr_writer(&fixture);
    fixture
        .execute("UPDATE rr_fcw_rows SET v = 10 WHERE id = 1")
        .expect("competing commit on a disjoint row");

    // Act
    let outcome = ["DELETE FROM rr_fcw_rows WHERE id = 2", "COMMIT"]
        .into_iter()
        .try_for_each(|sql| {
            fixture
                .cassie
                .execute_sql(&writer, sql, Vec::new())
                .map(|_| ())
        });
    let visible = fixture.rows("SELECT id, v FROM rr_fcw_rows ORDER BY id");

    // Assert
    assert!(outcome.is_ok(), "a disjoint RR delete must publish");
    assert_eq!(visible, vec![vec![Value::Int64(1), Value::Int64(10)]]);
}

/// Holds the keys of about a hundred changed rows.
const SMALL_HISTORY_BUDGET: usize = 16 * 1024;

fn small_history() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.repeatable_read_history_memory_budget_bytes = SMALL_HISTORY_BUDGET;
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE rr_large (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE rr_small (id INT PRIMARY KEY, v INT)",
        "INSERT INTO rr_small VALUES (1, 0)",
    ] {
        cassie
            .execute_sql(&session, sql, Vec::new())
            .expect("schema");
    }
    (cassie, session)
}

#[test]
fn should_write_more_rows_than_the_history_budget_holds() {
    // Arrange
    let (cassie, session) = small_history();
    let run = |sql: &str| cassie.execute_sql(&session, sql, Vec::new());

    // Act
    let inserted = run("INSERT INTO rr_large SELECT i, 0 FROM generate_series(1, 1000) AS s(i)");
    let updated = run("UPDATE rr_large SET v = 1");
    let deleted = run("DELETE FROM rr_large WHERE id > 10");

    // Assert
    assert!(inserted.is_ok(), "{inserted:?}");
    assert!(updated.is_ok(), "{updated:?}");
    assert!(deleted.is_ok(), "{deleted:?}");
    let left = run("SELECT count(*), sum(v)::bigint FROM rr_large").expect("read back");
    assert_eq!(left.rows(), [[Value::Int64(10), Value::Int64(10)]]);
}

#[test]
fn should_fail_an_older_writer_of_a_table_whose_changes_did_not_fit_the_history() {
    // Arrange
    let (cassie, session) = small_history();
    let run = |session: &CassieSession, sql: &str| cassie.execute_sql(session, sql, Vec::new());
    run(
        &session,
        "INSERT INTO rr_large SELECT i, 0 FROM generate_series(1, 1000) AS s(i)",
    )
    .expect("rows");
    let writers = ["rr_large", "rr_small"].map(|table| {
        let writer = cassie.create_session("tester", None);
        for sql in [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
            "SELECT count(*) FROM rr_small",
        ] {
            run(&writer, sql).expect("retained view");
        }
        (writer, format!("UPDATE {table} SET v = 2 WHERE id = 1"))
    });
    run(&session, "UPDATE rr_large SET v = 1").expect("competing commit");

    // Act
    let outcomes = writers.map(|(writer, update)| {
        run(&writer, &update).and_then(|_| run(&writer, "COMMIT").map(|_| ()))
    });

    // Assert
    let error = outcomes[0].as_ref().expect_err("row 1 changed");
    assert!(is_serialization_failure(error), "{error}");
    assert!(outcomes[1].is_ok(), "{:?}", outcomes[1]);
}
