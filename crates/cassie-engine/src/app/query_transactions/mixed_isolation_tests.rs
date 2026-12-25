//! READ COMMITTED and REPEATABLE READ transactions that write the same row.
//!
//! READ COMMITTED sets `a = 10` and REPEATABLE READ sets `b = 20`, so a lost
//! update shows in the final row. The second writer runs on its own thread; the
//! first one goes on once that writer waits or has finished.

use super::*;
use cassie_runtime::controls::QueryCancellationHandle;

#[path = "bulk_row_wait_tests.rs"]
mod bulk_row_wait_tests;
#[path = "unsessioned_row_write_tests.rs"]
mod unsessioned_row_write_tests;

const RC_UPDATE: &str = "UPDATE t SET a = 10 WHERE id = 1";
const RC_DELETE: &str = "DELETE FROM t WHERE id = 1";
const RC_UPSERT: &str = "INSERT INTO t VALUES (1, 0, 0, 1.5) ON CONFLICT (d) DO UPDATE SET a = 10";
const RR_UPDATE: &str = "UPDATE t SET b = 20 WHERE id = 1";
const RR_DELETE: &str = "DELETE FROM t WHERE id = 1";
/// A NUMERIC arbiter is not claimed before the first read, so only the row
/// itself can make this statement wait.
const RR_UPSERT: &str = "INSERT INTO t VALUES (1, 0, 0, 1.5) ON CONFLICT (d) DO UPDATE SET b = 20";
const RR_UPSERT_BY_ID: &str =
    "INSERT INTO t VALUES (1, 0, 0, 1.5) ON CONFLICT (id) DO UPDATE SET b = 20";
const RR_JOINED_UPDATE: &str = "UPDATE t SET b = 20 FROM (VALUES (1)) s(k) WHERE t.id = s.k";
const RR_JOINED_DELETE: &str = "DELETE FROM t USING (VALUES (1)) s(k) WHERE t.id = s.k";
const RR_MERGE: &str = "MERGE INTO t USING (SELECT 1 AS id) s ON t.id = s.id \
     WHEN MATCHED THEN UPDATE SET b = 20";
const RR_MERGE_DELETE: &str = "MERGE INTO t USING (SELECT 1 AS id) s ON t.id = s.id \
     WHEN MATCHED THEN DELETE";
/// A subquery sends a plain write through the joined path.
const RR_SUBQUERY_UPDATE: &str = "UPDATE t SET b = 20 WHERE id = (SELECT 1)";
const RR_SUBQUERY_DELETE: &str = "DELETE FROM t WHERE id = (SELECT 1)";
const SECOND_ROW: &str = "UPDATE t SET b = 20 WHERE id = 2";

struct Fixture {
    cassie: Cassie,
    rc: CassieSession,
    rr: CassieSession,
}

/// What became of the second writer, and row 1 after both transactions ended.
#[derive(Debug, PartialEq)]
struct Outcome {
    waited: bool,
    second: Result<(), &'static str>,
    row: Vec<Vec<Value>>,
}

/// Two open transactions. The REPEATABLE READ one has taken its snapshot.
fn fixture() -> Fixture {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let rc = cassie.create_session("rc", None);
    let rr = cassie.create_session("rr", None);
    let fixture = Fixture { cassie, rc, rr };
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, d NUMERIC(10, 2) UNIQUE)",
        "INSERT INTO t VALUES (1, 0, 0, 1.5), (2, 0, 0, 2.5)",
        "BEGIN",
    ] {
        fixture.run(&fixture.rc, sql);
    }
    for sql in ["BEGIN ISOLATION LEVEL REPEATABLE READ", "SELECT id FROM t"] {
        fixture.run(&fixture.rr, sql);
    }
    fixture
}

impl Fixture {
    fn run(&self, session: &CassieSession, sql: &str) -> QueryResult {
        self.cassie.execute_sql(session, sql, vec![]).expect(sql)
    }

    /// The SQLSTATE stands for a failed statement.
    fn write(&self, session: &CassieSession, sql: &str) -> Result<(), &'static str> {
        self.cassie
            .execute_sql(session, sql, vec![])
            .map(|_| ())
            .map_err(|error| error.descriptor().sql_state)
    }

    /// Runs `write` on its own thread and calls `go_on` once it waits or has
    /// finished. Returns whether it had to wait.
    fn beside<T: Send>(
        &self,
        write: impl FnOnce() -> T + Send,
        go_on: impl FnOnce(bool),
    ) -> (bool, T) {
        std::thread::scope(|scope| {
            let worker = scope.spawn(write);
            while !worker.is_finished() && self.waiting() == 0 {
                std::thread::yield_now();
            }
            let waited = !worker.is_finished();
            go_on(waited);
            (waited, worker.join().expect("second writer"))
        })
    }

    fn waiting(&self) -> usize {
        self.cassie.transaction_unique_waits.waiting_count()
    }

    fn claimed_rows(&self, session: &CassieSession) -> usize {
        self.cassie
            .transaction_unique_waits
            .snapshot_owner_rows(session.transaction_unique_owner_id())
            .len()
    }

    fn row(&self, id: i64) -> Vec<Vec<Value>> {
        let reader = self.cassie.create_session("reader", None);
        let sql = format!("SELECT id, a, b FROM t WHERE id = {id}");
        self.run(&reader, &sql).rows().to_vec()
    }
}

fn image(id: i64, a: i64, b: i64) -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(id), Value::Int64(a), Value::Int64(b)]]
}

/// READ COMMITTED runs `first` and stays open while REPEATABLE READ runs
/// `write`. A writer that does not wait commits before `end` runs.
fn repeatable_behind_read_committed(first: &[&str], end: &str, write: &str) -> Outcome {
    let fixture = fixture();
    let Fixture { rc, rr, .. } = &fixture;
    for sql in first {
        fixture.run(rc, sql);
    }
    let (waited, written) = fixture.beside(
        || fixture.write(rr, write),
        |waited| {
            if waited {
                fixture.run(rc, end);
            }
        },
    );
    let second = written.and_then(|()| fixture.write(rr, "COMMIT"));
    if !waited {
        fixture.run(rc, end);
    }
    Outcome {
        waited,
        second,
        row: fixture.row(1),
    }
}

/// REPEATABLE READ runs `first` and stays open while READ COMMITTED runs
/// `write`. REPEATABLE READ always commits before READ COMMITTED does.
fn read_committed_behind_repeatable(first: &str, write: &str) -> Outcome {
    let fixture = fixture();
    let Fixture { rc, rr, .. } = &fixture;
    fixture.run(rr, first);
    let (waited, written) = fixture.beside(
        || fixture.write(rc, write),
        |_| {
            fixture.run(rr, "COMMIT");
        },
    );
    let second = written.and_then(|()| fixture.write(rc, "COMMIT"));
    Outcome {
        waited,
        second,
        row: fixture.row(1),
    }
}

/// READ COMMITTED commits `committed` before REPEATABLE READ runs `write`.
fn repeatable_after(committed: &str, write: &str) -> Outcome {
    let fixture = fixture();
    let Fixture { rc, rr, .. } = &fixture;
    fixture.run(rc, committed);
    fixture.run(rc, "COMMIT");
    let written = fixture.write(rr, write);
    let second = written.and_then(|()| fixture.write(rr, "COMMIT"));
    Outcome {
        waited: false,
        second,
        row: fixture.row(1),
    }
}

fn waited(second: Result<(), &'static str>, row: Vec<Vec<Value>>) -> Outcome {
    Outcome {
        waited: true,
        second,
        row,
    }
}

#[test]
fn should_fail_a_repeatable_write_that_waited_for_a_committed_update() {
    // Arrange
    let writes = [RR_UPDATE, RR_DELETE, RR_UPSERT];

    // Act
    let outcomes =
        writes.map(|write| repeatable_behind_read_committed(&[RC_UPDATE], "COMMIT", write));

    // Assert
    let expected = writes.map(|_| waited(Err("40001"), image(1, 10, 0)));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_fail_a_repeatable_write_that_waited_for_a_committed_delete_or_upsert() {
    // Arrange
    let owners = [RC_DELETE, RC_UPSERT];

    // Act
    let outcomes =
        owners.map(|owner| repeatable_behind_read_committed(&[owner], "COMMIT", RR_UPDATE));

    // Assert
    let expected = [
        waited(Err("40001"), Vec::new()),
        waited(Err("40001"), image(1, 10, 0)),
    ];
    assert_eq!(outcomes, expected);
}

#[test]
fn should_apply_a_repeatable_write_after_the_row_owner_rolls_back() {
    // Arrange
    let writes = [RR_UPDATE, RR_DELETE, RR_UPSERT];

    // Act
    let outcomes =
        writes.map(|write| repeatable_behind_read_committed(&[RC_UPDATE], "ROLLBACK", write));

    // Assert
    let expected = [
        waited(Ok(()), image(1, 0, 20)),
        waited(Ok(()), Vec::new()),
        waited(Ok(()), image(1, 0, 20)),
    ];
    assert_eq!(outcomes, expected);
}

#[test]
fn should_apply_a_repeatable_write_after_the_row_owner_rolls_back_to_a_savepoint() {
    // Arrange
    let owner = ["SAVEPOINT before_update", RC_UPDATE];

    // Act
    let outcome =
        repeatable_behind_read_committed(&owner, "ROLLBACK TO SAVEPOINT before_update", RR_UPDATE);

    // Assert
    assert_eq!(outcome, waited(Ok(()), image(1, 0, 20)));
}

#[test]
fn should_keep_a_repeatable_commit_when_read_committed_writes_the_row_behind_it() {
    // Arrange
    let pairs = [
        (RR_UPDATE, RC_UPDATE, image(1, 10, 20)),
        (RR_UPSERT, RC_UPDATE, image(1, 10, 20)),
        (RR_UPSERT_BY_ID, RC_UPDATE, image(1, 10, 20)),
        (RR_DELETE, RC_UPDATE, Vec::new()),
        (RR_UPDATE, RC_UPSERT, image(1, 10, 20)),
        (RR_DELETE, RC_UPSERT, image(1, 0, 0)),
        (RR_UPDATE, RC_DELETE, Vec::new()),
    ];

    // Act
    let outcomes = pairs
        .iter()
        .map(|(first, second, _)| read_committed_behind_repeatable(first, second))
        .collect::<Vec<_>>();

    // Assert
    let expected = pairs.map(|(_, _, row)| waited(Ok(()), row));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_keep_failing_a_repeatable_write_after_the_other_writer_committed() {
    // Arrange
    let writes = [RR_UPDATE, RR_DELETE, RR_UPSERT, RR_UPSERT_BY_ID];

    // Act
    let outcomes = writes.map(|write| repeatable_after(RC_UPDATE, write));

    // Assert
    let expected = writes.map(|_| Outcome {
        waited: false,
        second: Err("40001"),
        row: image(1, 10, 0),
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn should_wait_for_the_row_owner_in_joined_repeatable_writes() {
    // Arrange
    let writes = [RR_JOINED_UPDATE, RR_JOINED_DELETE, RR_MERGE];

    // Act
    let committed =
        writes.map(|write| repeatable_behind_read_committed(&[RC_UPDATE], "COMMIT", write));
    let rolled_back =
        writes.map(|write| repeatable_behind_read_committed(&[RC_UPDATE], "ROLLBACK", write));

    // Assert
    let failed = writes.map(|_| waited(Err("40001"), image(1, 10, 0)));
    let applied = [
        waited(Ok(()), image(1, 0, 20)),
        waited(Ok(()), Vec::new()),
        waited(Ok(()), image(1, 0, 20)),
    ];
    assert_eq!(committed, failed);
    assert_eq!(rolled_back, applied);
}

#[test]
fn should_keep_a_joined_repeatable_commit_when_read_committed_writes_behind_it() {
    // Arrange
    let writes = [RR_JOINED_UPDATE, RR_JOINED_DELETE, RR_MERGE];

    // Act
    let outcomes = writes.map(|write| read_committed_behind_repeatable(write, RC_UPDATE));

    // Assert
    let expected = [
        waited(Ok(()), image(1, 10, 20)),
        waited(Ok(()), Vec::new()),
        waited(Ok(()), image(1, 10, 20)),
    ];
    assert_eq!(outcomes, expected);
}

#[test]
fn should_fail_a_joined_repeatable_write_on_a_row_deleted_after_the_snapshot() {
    // Arrange
    let writes = [
        RR_JOINED_UPDATE,
        RR_JOINED_DELETE,
        RR_MERGE,
        RR_MERGE_DELETE,
        RR_SUBQUERY_UPDATE,
        RR_SUBQUERY_DELETE,
    ];

    // Act
    let outcomes = writes.map(|write| repeatable_after(RC_DELETE, write));

    // Assert
    let expected = writes.map(|_| Outcome {
        waited: false,
        second: Err("40001"),
        row: Vec::new(),
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn should_skip_a_deleted_row_in_joined_read_committed_writes() {
    // Arrange
    let writes = [
        RR_JOINED_UPDATE,
        RR_JOINED_DELETE,
        RR_MERGE,
        RR_MERGE_DELETE,
        RR_SUBQUERY_UPDATE,
        RR_SUBQUERY_DELETE,
    ];

    // Act
    let outcomes = writes.map(|write| read_committed_behind_repeatable(RR_DELETE, write));

    // Assert
    let expected = writes.map(|_| waited(Ok(()), Vec::new()));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_skip_a_row_that_the_same_repeatable_merge_already_deleted() {
    // Arrange
    let fixture = fixture();
    let rr = &fixture.rr;
    for sql in [
        "ROLLBACK",
        "CREATE TABLE nodes (id INT PRIMARY KEY, parent INT, \
         FOREIGN KEY (parent) REFERENCES nodes(id) ON DELETE CASCADE)",
        "INSERT INTO nodes VALUES (1, NULL)",
        "INSERT INTO nodes VALUES (2, 1)",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
    ] {
        fixture.run(rr, sql);
    }

    // Act
    let merged = fixture.write(
        rr,
        "MERGE INTO nodes USING (VALUES (1), (2)) s(k) ON nodes.id = s.k \
         WHEN MATCHED THEN DELETE",
    );
    let committed = fixture.write(rr, "COMMIT");
    let left = fixture.run(rr, "SELECT id FROM nodes");

    // Assert
    assert_eq!((merged, committed), (Ok(()), Ok(())));
    assert_eq!(left.rows(), Vec::<Vec<Value>>::new());
}

#[test]
fn should_skip_a_row_that_a_cte_of_the_same_repeatable_update_deleted() {
    // Arrange
    let fixture = fixture();
    let rr = &fixture.rr;

    // Act
    let updated = fixture.write(
        rr,
        "WITH d AS (DELETE FROM t WHERE id = 1 RETURNING id) \
         UPDATE t SET b = 20 FROM d WHERE t.id = d.id",
    );
    let committed = fixture.write(rr, "COMMIT");

    // Assert
    assert_eq!((updated, committed), (Ok(()), Ok(())));
    assert_eq!(fixture.row(1), Vec::<Vec<Value>>::new());
    assert_eq!(fixture.row(2), image(2, 0, 0));
}

#[test]
fn should_insert_the_proposed_row_when_a_repeatable_upsert_waited_for_a_delete() {
    // Arrange
    let writes = [RR_UPSERT, RR_UPSERT_BY_ID];

    // Act
    let outcomes =
        writes.map(|write| repeatable_behind_read_committed(&[RC_DELETE], "COMMIT", write));

    // Assert
    let expected = writes.map(|_| waited(Ok(()), image(1, 0, 0)));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_make_an_autocommit_update_wait_for_a_repeatable_row_owner() {
    // Arrange
    let fixture = fixture();
    let autocommit = fixture.cassie.create_session("autocommit", None);
    fixture.run(&fixture.rr, RR_UPDATE);
    let mut committed = Ok(());

    // Act
    let (waited, updated) = fixture.beside(
        || fixture.write(&autocommit, RC_UPDATE),
        |_| committed = fixture.write(&fixture.rr, "COMMIT"),
    );

    // Assert
    assert!(waited);
    assert_eq!((committed, updated), (Ok(()), Ok(())));
    assert_eq!(fixture.row(1), image(1, 10, 20));
}

#[test]
fn should_apply_a_second_repeatable_write_after_the_first_rolls_back() {
    // Arrange
    let fixture = fixture();
    let second = fixture.cassie.create_session("second", None);
    fixture.run(&second, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    fixture.run(&second, "SELECT id FROM t");
    fixture.run(&fixture.rr, "UPDATE t SET a = 10 WHERE id = 1");

    // Act
    let (waited, updated) = fixture.beside(
        || fixture.write(&second, RR_UPDATE),
        |_| {
            fixture.run(&fixture.rr, "ROLLBACK");
        },
    );
    let committed = fixture.write(&second, "COMMIT");

    // Assert
    assert!(waited);
    assert_eq!((updated, committed), (Ok(()), Ok(())));
    assert_eq!(fixture.row(1), image(1, 0, 20));
}

#[test]
fn should_leave_no_claim_when_a_repeatable_row_wait_is_canceled() {
    // Arrange
    let fixture = fixture();
    let Fixture { cassie, rc, rr } = &fixture;
    fixture.run(rc, RC_UPDATE);
    fixture.run(rr, SECOND_ROW);
    let claimed_before = fixture.claimed_rows(rr);
    let cancellation = QueryCancellationHandle::new();

    // Act
    let (waited, canceled) = fixture.beside(
        || {
            cassie
                .execute_sql_with_cancellation_converted(
                    rr,
                    RR_UPDATE,
                    vec![],
                    &cancellation,
                    |_, _| Ok(()),
                )
                .map_err(|error| error.descriptor().sql_state)
        },
        |_| {
            cancellation.cancel();
        },
    );
    let claimed_after = fixture.claimed_rows(rr);
    let waiting_after = fixture.waiting();
    fixture.run(rr, "ROLLBACK");
    fixture.run(rc, "COMMIT");

    // Assert
    assert!(waited);
    assert_eq!(canceled, Err("57014"));
    assert_eq!((claimed_before, claimed_after), (1, 1));
    assert_eq!(waiting_after, 0);
    assert!(!cassie.transaction_unique_waits.has_row_owners());
    assert_eq!(fixture.row(1), image(1, 10, 0));
}

#[test]
fn should_leave_no_claim_when_a_repeatable_row_wait_times_out() {
    // Arrange
    let fixture = fixture();
    let Fixture { cassie, rc, rr } = &fixture;
    fixture.run(rc, RC_UPDATE);
    fixture.run(rr, "SET LOCAL statement_timeout = '50'");

    // Act
    let timed_out = fixture.write(rr, RR_UPDATE);
    let claimed_after = fixture.claimed_rows(rr);
    let waiting_after = fixture.waiting();
    fixture.run(rr, "ROLLBACK");
    fixture.run(rc, "COMMIT");

    // Assert
    assert_eq!(timed_out, Err("57014"));
    assert_eq!((claimed_after, waiting_after), (0, 0));
    assert!(!cassie.transaction_unique_waits.has_row_owners());
    assert_eq!(fixture.row(1), image(1, 10, 0));
}

/// Rows that a transaction of the selected session owns after each statement.
fn claims_after_each_statement(session: impl Fn(&Fixture) -> &CassieSession) -> Vec<usize> {
    let fixture = fixture();
    let session = session(&fixture);
    [
        "UPDATE t SET b = 1 WHERE id = 1",
        "SAVEPOINT s",
        "UPDATE t SET b = 1 WHERE id = 2",
        "ROLLBACK TO SAVEPOINT s",
        "UPDATE t SET b = 1 / a WHERE id = 2",
        "ROLLBACK TO SAVEPOINT s",
        "COMMIT",
    ]
    .iter()
    .map(|sql| {
        let _ = fixture.write(session, sql);
        fixture.claimed_rows(session)
    })
    .collect()
}

#[test]
fn should_hold_repeatable_row_claims_exactly_as_long_as_read_committed_ones() {
    // Arrange
    let read_committed = claims_after_each_statement(|fixture| &fixture.rc);

    // Act
    let repeatable = claims_after_each_statement(|fixture| &fixture.rr);

    // Assert
    assert_eq!(repeatable, read_committed);
    assert_eq!(repeatable[..4], [1, 1, 2, 1]);
    assert_eq!(repeatable[5..], [1, 0]);
}

#[test]
fn should_release_repeatable_row_claims_when_the_transaction_rolls_back() {
    // Arrange
    let fixture = fixture();
    let waits = &fixture.cassie.transaction_unique_waits;
    fixture.run(&fixture.rr, RR_UPDATE);
    let owned = waits.has_row_owners();

    // Act
    fixture.run(&fixture.rr, "ROLLBACK");

    // Assert
    assert!(owned);
    assert!(!waits.has_row_owners());
}

#[test]
fn should_release_repeatable_row_claims_when_the_connection_drops() {
    // Arrange
    let fixture = fixture();
    fixture.run(&fixture.rr, RR_UPDATE);
    let Fixture { cassie, rr, .. } = fixture;
    let owned = cassie.transaction_unique_waits.has_row_owners();

    // Act
    drop(rr);

    // Assert
    assert!(owned);
    assert!(!cassie.transaction_unique_waits.has_row_owners());
}

/// READ COMMITTED owns row 1 and REPEATABLE READ owns row 2. `blocked` waits for
/// the row of `victim`, which then closes the cycle and rolls back.
fn deadlock(
    fixture: &Fixture,
    (blocked, blocked_sql): (&CassieSession, &str),
    (victim, victim_sql): (&CassieSession, &str),
) -> (bool, Result<(), &'static str>, Result<(), &'static str>) {
    fixture.run(&fixture.rc, RC_UPDATE);
    fixture.run(&fixture.rr, SECOND_ROW);
    let mut refused = Ok(());
    let (waited, written) = fixture.beside(
        || fixture.write(blocked, blocked_sql),
        |_| {
            refused = fixture.write(victim, victim_sql);
            fixture.run(victim, "ROLLBACK");
        },
    );
    let finished = written.and_then(|()| fixture.write(blocked, "COMMIT"));
    (waited, refused, finished)
}

#[test]
fn should_report_a_deadlock_between_the_isolation_levels() {
    // Arrange
    let read_committed_waits = fixture();
    let repeatable_waits = fixture();
    let rc_on_second_row = "UPDATE t SET a = 10 WHERE id = 2";

    // Act
    let repeatable_refused = deadlock(
        &read_committed_waits,
        (&read_committed_waits.rc, rc_on_second_row),
        (&read_committed_waits.rr, RR_UPDATE),
    );
    let read_committed_refused = deadlock(
        &repeatable_waits,
        (&repeatable_waits.rr, RR_UPDATE),
        (&repeatable_waits.rc, rc_on_second_row),
    );

    // Assert
    assert_eq!(repeatable_refused, (true, Err("40P01"), Ok(())));
    assert_eq!(read_committed_refused, (true, Err("40P01"), Ok(())));
    assert_eq!(read_committed_waits.row(1), image(1, 10, 0));
    assert_eq!(read_committed_waits.row(2), image(2, 10, 0));
    assert_eq!(repeatable_waits.row(1), image(1, 0, 20));
    assert_eq!(repeatable_waits.row(2), image(2, 0, 20));
}

#[test]
fn should_select_repeatable_targets_from_the_retained_view() {
    // Arrange
    let fixture = fixture();
    let Fixture { rc, rr, .. } = &fixture;
    fixture.run(rc, "UPDATE t SET a = 5 WHERE id = 2");
    fixture.run(rc, "COMMIT");

    // Act
    let updated = fixture.run(
        rr,
        "UPDATE t SET b = a + 20 WHERE a = 0 AND id = 2 RETURNING id, b",
    );
    let committed = fixture.write(rr, "COMMIT");

    // Assert
    assert_eq!(updated.rows(), &[row(2, 20)]);
    assert_eq!(committed, Err("40001"));
    assert_eq!(fixture.row(2), image(2, 5, 0));
}

#[test]
fn should_evaluate_a_repeatable_filter_once_for_each_row() {
    // Arrange
    let fixture = fixture();
    let rr = &fixture.rr;
    for sql in [
        "ROLLBACK",
        "CREATE SEQUENCE evaluated",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
    ] {
        fixture.run(rr, sql);
    }

    // Act
    fixture.run(rr, "UPDATE t SET b = 20 WHERE nextval('evaluated') > 0");
    fixture.run(rr, "COMMIT");
    let next = fixture.run(rr, "SELECT nextval('evaluated')");

    // Assert
    assert_eq!(next.rows(), &[vec![Value::Int64(3)]]);
    assert_eq!(fixture.row(1), image(1, 0, 20));
    assert_eq!(fixture.row(2), image(2, 0, 20));
}

#[test]
fn should_let_repeatable_writes_see_the_transactions_own_rows() {
    // Arrange
    let fixture = fixture();
    let rr = &fixture.rr;

    // Act
    for sql in [
        "UPDATE t SET b = b + 1",
        "INSERT INTO t VALUES (3, 0, 0, 3.5)",
        "UPDATE t SET b = b + 1",
        "DELETE FROM t WHERE b = 1",
    ] {
        fixture.run(rr, sql);
    }
    let affected = fixture.run(
        rr,
        "WITH u AS (UPDATE t SET b = b + 1 WHERE id = 1 RETURNING b) \
         SELECT u.b, t.b FROM u CROSS JOIN t WHERE t.id = 1",
    );
    fixture.run(rr, "COMMIT");

    // Assert
    assert_eq!(affected.rows(), &[row(3, 2)]);
    assert_eq!(fixture.row(1), image(1, 0, 3));
    assert_eq!(fixture.row(2), image(2, 0, 2));
    assert_eq!(fixture.row(3), Vec::<Vec<Value>>::new());
}
