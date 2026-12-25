//! A write evaluates its `WHERE` once, though it checks the rows that it locked
//! again. Only a row that another transaction changed is evaluated again, with
//! the values that the subqueries of the statement returned.

use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::types::Value;
use cassie_runtime::{CassieError, QueryResult};

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const HANG_GUARD: Duration = Duration::from_secs(10);
const DELETE_PICKED: &str =
    "DELETE FROM held WHERE id IN (SELECT id FROM held ORDER BY random() LIMIT 1)";

fn held(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "INSERT INTO held VALUES (1, 0), (2, 0), (3, 0), (4, 0)",
            "CREATE TABLE other (id INT)",
            "INSERT INTO other VALUES (1), (2), (3), (4)",
            "CREATE SEQUENCE q",
        ],
    )
}

fn ints(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

fn ids(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT id FROM held ORDER BY id")
}

/// The value that follows the last one that a statement took.
fn next_value(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT nextval('q')")
}

/// The command tags of `statements`, run in one transaction, which locks the
/// rows that a write selects and then checks them again.
fn transaction(fixture: &SqlFixture, begin: &str, statements: &[&str]) -> Vec<String> {
    fixture.execute(begin).expect(begin);
    let commands = statements
        .iter()
        .map(|sql| fixture.execute(sql).expect(sql).command().to_owned())
        .collect();
    fixture.execute("COMMIT").expect("commit");
    commands
}

/// Whether a statement waits for the owner of a row before the guard ends.
fn reaches_a_wait(cassie: &Cassie) -> bool {
    let started = Instant::now();
    while started.elapsed() < HANG_GUARD {
        if cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1) {
            return true;
        }
        std::thread::yield_now();
    }
    false
}

/// Runs `statement` in another session while a transaction holds the rows that
/// `lock` wrote, and commits that transaction once the statement waits.
fn after_a_wait(
    fixture: &SqlFixture,
    lock: &str,
    statement: &str,
) -> Result<QueryResult, CassieError> {
    fixture.execute("BEGIN").expect("begin");
    fixture.execute(lock).expect(lock);
    let waiter = fixture.cassie.create_session("tester", None);
    std::thread::scope(|scope| {
        let reply = scope.spawn(|| fixture.cassie.execute_sql(&waiter, statement, vec![]));
        let blocked = reaches_a_wait(&fixture.cassie);
        fixture.execute("COMMIT").expect("commit");
        assert!(blocked, "{statement} must wait for the owner");
        reply.join().expect("waiting session")
    })
}

#[test]
fn should_delete_the_row_that_a_sequence_subquery_names_in_a_transaction() {
    // Arrange
    let fixture = held("once-delete");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["DELETE FROM held WHERE id = (SELECT nextval('q'))"],
    );

    // Assert
    assert_eq!(commands, ["DELETE 1"]);
    assert_eq!(ids(&fixture), ints(&[2, 3, 4]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_update_the_row_that_a_sequence_subquery_names_in_a_transaction() {
    // Arrange
    let fixture = held("once-update");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["UPDATE held SET v = 1 WHERE id = (SELECT nextval('q'))"],
    );

    // Assert
    assert_eq!(commands, ["UPDATE 1"]);
    assert_eq!(fixture.rows("SELECT id FROM held WHERE v = 1"), ints(&[1]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_run_a_sequence_subquery_once_for_each_statement_of_a_transaction() {
    // Arrange
    let fixture = held("once-repeated");
    let delete = "DELETE FROM held WHERE id = (SELECT nextval('q'))";

    // Act
    let commands = transaction(&fixture, "BEGIN", &[delete, delete]);

    // Assert
    assert_eq!(commands, ["DELETE 1", "DELETE 1"]);
    assert_eq!(ids(&fixture), ints(&[3, 4]));
    assert_eq!(next_value(&fixture), ints(&[3]));
}

#[test]
fn should_delete_one_row_that_each_random_subquery_picks() {
    // Arrange
    let fixture = held("once-random");
    fixture
        .execute("INSERT INTO held SELECT g, 0 FROM generate_series(5, 64) g")
        .expect("more rows");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &[DELETE_PICKED, DELETE_PICKED, DELETE_PICKED],
    );

    // Assert
    assert_eq!(commands, ["DELETE 1", "DELETE 1", "DELETE 1"]);
    assert_eq!(fixture.rows("SELECT count(*) FROM held"), ints(&[61]));
}

#[test]
fn should_run_a_sequence_subquery_once_in_a_repeatable_read_write() {
    // Arrange
    let fixture = held("once-repeatable");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        &["UPDATE held SET v = 1 WHERE id = (SELECT nextval('q'))"],
    );

    // Assert
    assert_eq!(commands, ["UPDATE 1"]);
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_run_a_sequence_subquery_once_in_a_delete_using_a_table() {
    // Arrange
    let fixture = held("once-using");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["DELETE FROM held h USING other o \
           WHERE h.id = o.id AND o.id = (SELECT nextval('q'))"],
    );

    // Assert
    assert_eq!(commands, ["DELETE 1"]);
    assert_eq!(ids(&fixture), ints(&[2, 3, 4]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_run_a_sequence_subquery_once_in_an_update_from_a_table() {
    // Arrange
    let fixture = held("once-from");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["UPDATE held h SET v = 1 FROM other o \
           WHERE h.id = o.id AND o.id = (SELECT nextval('q'))"],
    );

    // Assert
    assert_eq!(commands, ["UPDATE 1"]);
    assert_eq!(fixture.rows("SELECT id FROM held WHERE v = 1"), ints(&[1]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_run_a_sequence_subquery_of_a_merge_condition_once() {
    // Arrange
    let fixture = held("once-merge");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &[
            "MERGE INTO held h USING (VALUES (1)) s(x) ON h.id = (SELECT nextval('q')) \
           WHEN MATCHED THEN DELETE",
        ],
    );

    // Assert
    assert_eq!(commands, ["MERGE 1"]);
    assert_eq!(ids(&fixture), ints(&[2, 3, 4]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_run_a_sequence_subquery_once_in_a_modifying_with_query() {
    // Arrange
    let fixture = held("once-with");

    // Act
    let deleted = fixture.rows(
        "WITH d AS (DELETE FROM held WHERE id = (SELECT nextval('q')) RETURNING id) \
         SELECT id FROM d",
    );

    // Assert
    assert_eq!(deleted, ints(&[1]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_call_a_volatile_function_of_a_delete_condition_once_for_each_row() {
    // Arrange
    let fixture = held("once-direct-delete");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["DELETE FROM held WHERE nextval('q') <= 4"],
    );

    // Assert
    assert_eq!(commands, ["DELETE 4"]);
    assert_eq!(next_value(&fixture), ints(&[5]));
}

#[test]
fn should_call_a_volatile_function_of_an_update_condition_once_for_each_row() {
    // Arrange
    let fixture = held("once-direct-update");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["UPDATE held SET v = 1 WHERE nextval('q') <= 4"],
    );

    // Assert
    assert_eq!(commands, ["UPDATE 4"]);
    assert_eq!(next_value(&fixture), ints(&[5]));
}

#[test]
fn should_call_a_volatile_function_of_a_merge_condition_once_for_each_pair() {
    // Arrange
    let fixture = held("once-direct-merge");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &[
            "MERGE INTO held h USING (VALUES (1)) s(x) ON h.v = 0 AND nextval('q') <= 4 \
           WHEN MATCHED THEN DELETE",
        ],
    );

    // Assert
    assert_eq!(commands, ["MERGE 4"]);
    assert_eq!(next_value(&fixture), ints(&[5]));
}

#[test]
fn should_run_a_volatile_correlated_subquery_once_for_each_row() {
    // Arrange
    let fixture = held("once-correlated");

    // Act
    let commands = transaction(
        &fixture,
        "BEGIN",
        &["UPDATE held h SET v = 1 WHERE (SELECT nextval('q') WHERE h.id > 0) <= 4"],
    );

    // Assert
    assert_eq!(commands, ["UPDATE 4"]);
    assert_eq!(next_value(&fixture), ints(&[5]));
}

#[test]
fn should_call_a_volatile_function_beside_a_subquery_once_for_each_row() {
    // Arrange
    let writes = [
        "DELETE FROM held WHERE id IN (SELECT id FROM other) AND nextval('q') <= 4",
        "DELETE FROM held WHERE nextval('q') <= 4 \
         AND EXISTS (SELECT 1 FROM other o WHERE o.id = held.id)",
        "DELETE FROM held WHERE id <= (SELECT max(id) FROM other) AND nextval('q') <= 4",
        "DELETE FROM held USING other o WHERE o.id = held.id \
         AND held.id IN (SELECT id FROM other) AND nextval('q') <= 4",
        "UPDATE held SET v = 1 WHERE id IN (SELECT id FROM other) \
         AND CASE WHEN id > 0 THEN nextval('q') ELSE 0 END <= 4",
        "UPDATE held SET v = 1 FROM other o WHERE o.id = held.id \
         AND EXISTS (SELECT 1 FROM other x WHERE x.id = held.id) AND nextval('q') <= 4",
        "MERGE INTO held USING other o ON o.id = held.id \
         AND EXISTS (SELECT 1 FROM other x WHERE x.id = held.id) AND nextval('q') <= 4 \
         WHEN MATCHED THEN UPDATE SET v = 1",
    ];

    for (index, write) in writes.into_iter().enumerate() {
        let fixture = held(&format!("once-beside-{index}"));

        // Act
        let changed = fixture.execute(write).expect(write);

        // Assert
        assert!(changed.command().ends_with(" 4"), "{write}");
        assert_eq!(next_value(&fixture), ints(&[5]), "{write}");
    }
}

#[test]
fn should_leave_out_a_row_before_a_volatile_function_beside_a_subquery_is_called() {
    // Arrange
    let fixture = held("once-beside-plain");

    // Act
    let deleted = fixture
        .execute(
            "DELETE FROM held WHERE id <= 2 AND id IN (SELECT id FROM other) \
             AND nextval('q') <= 4",
        )
        .expect("delete");

    // Assert
    assert_eq!(deleted.command(), "DELETE 2");
    assert_eq!(ids(&fixture), ints(&[3, 4]));
    assert_eq!(next_value(&fixture), ints(&[3]));
}

#[test]
fn should_delete_about_half_of_the_rows_that_a_random_condition_names() {
    // Arrange
    let fixture = held("once-half");
    fixture
        .execute("INSERT INTO held SELECT g, 0 FROM generate_series(5, 400) g")
        .expect("more rows");

    // Act
    transaction(
        &fixture,
        "BEGIN",
        &["DELETE FROM held WHERE random() < 0.5"],
    );

    // Assert
    let left = fixture.rows("SELECT count(*) FROM held");
    let Value::Int64(left) = left[0][0] else {
        panic!("count must be a number: {left:?}");
    };
    // Evaluating twice for each row would leave about 300 of 400 rows.
    assert!((150..=250).contains(&left), "rows left: {left}");
}

#[test]
fn should_delete_the_row_that_a_sequence_subquery_named_before_a_wait() {
    // Arrange
    let fixture = held("once-wait");

    // Act
    let reply = after_a_wait(
        &fixture,
        "UPDATE held SET v = 9 WHERE id = 1",
        "DELETE FROM held WHERE id = (SELECT nextval('q'))",
    );

    // Assert
    assert_eq!(reply.expect("delete").command(), "DELETE 1");
    assert_eq!(ids(&fixture), ints(&[2, 3, 4]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_keep_a_sequence_value_for_a_row_that_changed_during_a_wait() {
    // Arrange
    let fixture = held("once-wait-changed");

    // Act
    let reply = after_a_wait(
        &fixture,
        "UPDATE held SET v = 9 WHERE id = 1",
        "DELETE FROM held WHERE id = (SELECT nextval('q')) AND v = 0",
    );

    // Assert
    assert_eq!(reply.expect("delete").command(), "DELETE 0");
    assert_eq!(ids(&fixture), ints(&[1, 2, 3, 4]));
    assert_eq!(next_value(&fixture), ints(&[2]));
}

#[test]
fn should_delete_the_row_that_a_random_subquery_named_before_a_wait() {
    // Arrange
    let fixture = held("once-wait-random");
    fixture
        .execute("INSERT INTO held SELECT g, 0 FROM generate_series(5, 64) g")
        .expect("more rows");

    // Act
    let reply = after_a_wait(&fixture, "UPDATE held SET v = 9", DELETE_PICKED);

    // Assert
    assert_eq!(reply.expect("delete").command(), "DELETE 1");
    assert_eq!(fixture.rows("SELECT count(*) FROM held"), ints(&[63]));
}

// Control: passes without the fix as well.
#[test]
fn should_check_a_correlated_subquery_against_the_row_committed_during_a_wait() {
    // Arrange
    let fixture = held("once-wait-correlated");
    for sql in ["CREATE TABLE marks (v INT)", "INSERT INTO marks VALUES (0)"] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let reply = after_a_wait(
        &fixture,
        "UPDATE held SET v = 9 WHERE id = 1",
        "DELETE FROM held h WHERE h.id = 1 AND EXISTS (SELECT 1 FROM marks m WHERE m.v = h.v)",
    );

    // Assert
    assert_eq!(reply.expect("delete").command(), "DELETE 0");
    assert_eq!(ids(&fixture), ints(&[1, 2, 3, 4]));
}

// Control: passes without the fix as well.
#[test]
fn should_check_a_volatile_condition_again_for_a_row_changed_during_a_wait() {
    // Arrange
    let fixture = held("once-wait-volatile");

    // Act
    let reply = after_a_wait(
        &fixture,
        "UPDATE held SET v = 9 WHERE id = 1",
        "DELETE FROM held WHERE v = 0 AND nextval('q') > 0",
    );

    // Assert
    assert_eq!(reply.expect("delete").command(), "DELETE 3");
    assert_eq!(ids(&fixture), ints(&[1]));
}

// Control: passes without the fix as well.
#[test]
fn should_apply_a_volatile_update_to_the_row_committed_during_a_wait() {
    // Arrange
    let fixture = held("once-wait-apply");

    // Act
    let reply = after_a_wait(
        &fixture,
        "UPDATE held SET v = 9 WHERE id = 1",
        "UPDATE held SET v = v + 1 WHERE nextval('q') > 0",
    );

    // Assert
    assert_eq!(reply.expect("update").command(), "UPDATE 4");
    assert_eq!(
        fixture.rows("SELECT v FROM held ORDER BY id"),
        ints(&[10, 1, 1, 1])
    );
}
