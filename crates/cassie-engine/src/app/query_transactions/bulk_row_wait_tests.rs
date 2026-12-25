//! `COPY` into explicit row ids and retention deletes, beside another
//! transaction that writes the same rows (#2103).

use super::*;
use crate::sql::ast::{CopyFormat, CopyStatement};

/// One day after the rows of [`events`] expired.
const ENFORCE_AT: &str = "ENFORCE RETENTION POLICY keep AT '2026-06-02T00:00:00Z'";
const ENFORCE_DUE: &str = "ENFORCE RETENTION POLICY keep DUE AT '2026-06-02T00:00:00Z'";
const UPDATE_ROW: &str = "UPDATE ev SET v = 1 WHERE k = 1";
/// Moves the row out of the reach of the policy.
const RENEW_ROW: &str = "UPDATE ev SET v = 1, ts = '2026-06-01T00:00:00Z' WHERE k = 1";
const COPIED: &str = "r1,1,50,2026-01-01T00:00:00Z\n";

/// Rows `r1` with `k = 1` and `r2` with `k = 2`, both with `v = 0`.
fn events() -> Fixture {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let rc = cassie.create_session("rc", None);
    let rr = cassie.create_session("rr", None);
    let fixture = Fixture { cassie, rc, rr };
    for sql in [
        "CREATE TABLE ev (k INT, v INT, ts TIMESTAMP)",
        "CREATE RETENTION POLICY keep ON ev USING ts RETAIN FOR '30 days'",
        "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-06-02T00:00:00Z'",
    ] {
        fixture.run(&fixture.rc, sql);
    }
    let rows = "r1,1,0,2026-01-01T00:00:00Z\nr2,2,0,2026-06-01T00:00:00Z\n";
    assert_eq!(copy(&fixture, &fixture.rc, rows), Ok(2));
    fixture
}

fn copy_with(
    fixture: &Fixture,
    session: &CassieSession,
    rows: &str,
    cancellation: &QueryCancellationHandle,
) -> Result<usize, &'static str> {
    let columns = ["_id", "k", "v", "ts"].map(str::to_owned).to_vec();
    let statement = CopyStatement {
        table: "ev".into(),
        columns,
        format: CopyFormat::Csv,
        header: false,
    };
    fixture
        .cassie
        .copy_from_csv_stdin_with_cancellation(session, &statement, rows.as_bytes(), cancellation)
        .map_err(|error| error.descriptor().sql_state)
}

fn copy(fixture: &Fixture, session: &CassieSession, rows: &str) -> Result<usize, &'static str> {
    copy_with(fixture, session, rows, &QueryCancellationHandle::new())
}

fn stored(fixture: &Fixture) -> Vec<Vec<Value>> {
    let reader = fixture.cassie.create_session("reader", None);
    fixture
        .run(&reader, "SELECT k, v FROM ev ORDER BY k")
        .rows()
        .to_vec()
}

fn rows(rows: &[(i64, i64)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(k, v)| vec![Value::Int64(*k), Value::Int64(*v)])
        .collect()
}

/// Runs `second` beside an open transaction that ran `first` and that ends with
/// `end`. A second writer that does not wait finishes before `end` runs.
fn beside_open_write(
    first: &str,
    end: &str,
    second: impl FnOnce(&Fixture) -> Result<(), &'static str> + Send,
) -> Outcome {
    let fixture = events();
    fixture.run(&fixture.rc, "BEGIN");
    fixture.run(&fixture.rc, first);
    let (waited, second) = fixture.beside(
        || second(&fixture),
        |waited| {
            if waited {
                fixture.run(&fixture.rc, end);
            }
        },
    );
    if !waited {
        fixture.run(&fixture.rc, end);
    }
    assert!(!fixture.cassie.transaction_unique_waits.has_row_owners());
    Outcome {
        waited,
        second,
        row: stored(&fixture),
    }
}

/// Copies over row `r1`, in a transaction when `begin` is not empty.
fn copy_in(fixture: &Fixture, begin: &[&str]) -> Result<(), &'static str> {
    for sql in begin {
        fixture.run(&fixture.rr, sql);
    }
    let copied = copy(fixture, &fixture.rr, COPIED).map(|_| ());
    if begin.is_empty() {
        return copied;
    }
    let end = if copied.is_ok() { "COMMIT" } else { "ROLLBACK" };
    copied.and(fixture.write(&fixture.rr, end))
}

#[test]
fn should_copy_over_a_row_after_its_open_update_ends() {
    // Arrange
    let begins: [&[&str]; 2] = [&[], &["BEGIN"]];
    let ends = ["COMMIT", "ROLLBACK"];

    // Act
    let outcomes = begins.map(|begin| {
        ends.map(|end| beside_open_write(UPDATE_ROW, end, |fixture| copy_in(fixture, begin)))
    });

    // Assert
    let expected = begins.map(|_| ends.map(|_| waited(Ok(()), rows(&[(1, 50), (2, 0)]))));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_refuse_a_repeatable_copy_over_a_row_that_was_updated_while_it_waited() {
    // Arrange
    let begin = ["BEGIN ISOLATION LEVEL REPEATABLE READ", "SELECT k FROM ev"];

    // Act
    let outcomes = ["COMMIT", "ROLLBACK"]
        .map(|end| beside_open_write(UPDATE_ROW, end, |fixture| copy_in(fixture, &begin)));

    // Assert
    let expected = [
        waited(Err("40001"), rows(&[(1, 1), (2, 0)])),
        waited(Ok(()), rows(&[(1, 50), (2, 0)])),
    ];
    assert_eq!(outcomes, expected);
}

#[test]
fn should_update_a_copied_row_after_its_open_copy_ends() {
    // Arrange
    let update = "UPDATE ev SET v = v + 1 WHERE k = 1";
    let ends = ["COMMIT", "ROLLBACK"];

    // Act
    let outcomes = ends.map(|end| {
        let fixture = events();
        fixture.run(&fixture.rc, "BEGIN");
        assert_eq!(copy(&fixture, &fixture.rc, COPIED), Ok(1));
        let (waited, second) = fixture.beside(
            || fixture.write(&fixture.rr, update),
            |_| {
                fixture.run(&fixture.rc, end);
            },
        );
        Outcome {
            waited,
            second,
            row: stored(&fixture),
        }
    });

    // Assert
    let expected = [51, 1].map(|v| waited(Ok(()), rows(&[(1, v), (2, 0)])));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_copy_other_rows_beside_an_open_update() {
    // Arrange
    let copied = |fixture: &Fixture| {
        copy(fixture, &fixture.rr, "r3,3,30,2026-06-01T00:00:00Z\n").map(|_| ())
    };

    // Act
    let outcome = beside_open_write(UPDATE_ROW, "COMMIT", copied);

    // Assert
    let expected = Outcome {
        waited: false,
        second: Ok(()),
        row: rows(&[(1, 1), (2, 0), (3, 30)]),
    };
    assert_eq!(outcome, expected);
}

#[test]
fn should_store_nothing_when_the_row_wait_of_a_copy_is_canceled() {
    // Arrange
    let fixture = events();
    fixture.run(&fixture.rc, "BEGIN");
    fixture.run(&fixture.rc, UPDATE_ROW);
    let cancellation = QueryCancellationHandle::new();
    let copied = format!("r3,3,30,2026-06-01T00:00:00Z\n{COPIED}");

    // Act
    let (waited, copied) = fixture.beside(
        || copy_with(&fixture, &fixture.rr, &copied, &cancellation),
        |_| {
            cancellation.cancel();
        },
    );
    let waiting = fixture.waiting();
    fixture.run(&fixture.rc, "COMMIT");

    // Assert
    assert_eq!((waited, copied, waiting), (true, Err("57014"), 0));
    assert!(!fixture.cassie.transaction_unique_waits.has_row_owners());
    assert_eq!(stored(&fixture), rows(&[(1, 1), (2, 0)]));
}

#[test]
fn should_enforce_retention_after_an_open_update_of_an_expired_row_ends() {
    // Arrange
    let modes = [ENFORCE_AT, ENFORCE_DUE];
    let cases = [
        (UPDATE_ROW, "COMMIT", rows(&[(2, 0)])),
        (UPDATE_ROW, "ROLLBACK", rows(&[(2, 0)])),
        (RENEW_ROW, "COMMIT", rows(&[(1, 1), (2, 0)])),
        (RENEW_ROW, "ROLLBACK", rows(&[(2, 0)])),
    ];

    // Act
    let outcomes = modes.map(|enforce| {
        cases.each_ref().map(|(first, end, _)| {
            beside_open_write(first, end, |fixture| fixture.write(&fixture.rr, enforce))
        })
    });

    // Assert
    let expected = modes.map(|_| {
        cases
            .each_ref()
            .map(|(_, _, stored)| waited(Ok(()), stored.clone()))
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn should_enforce_retention_beside_an_open_update_of_a_kept_row() {
    // Arrange
    let modes = [ENFORCE_AT, ENFORCE_DUE];

    // Act
    let outcomes = modes.map(|enforce| {
        beside_open_write("UPDATE ev SET v = 1 WHERE k = 2", "COMMIT", |fixture| {
            fixture.write(&fixture.rr, enforce)
        })
    });

    // Assert
    let expected = modes.map(|_| Outcome {
        waited: false,
        second: Ok(()),
        row: rows(&[(2, 1)]),
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn should_keep_every_row_when_the_row_wait_of_retention_is_canceled() {
    // Arrange
    let modes = [ENFORCE_AT, ENFORCE_DUE];

    // Act
    let outcomes = modes.map(|enforce| {
        let fixture = events();
        fixture.run(&fixture.rc, "BEGIN");
        fixture.run(&fixture.rc, UPDATE_ROW);
        let cancellation = QueryCancellationHandle::new();
        let (waited, enforced) = fixture.beside(
            || {
                fixture
                    .cassie
                    .execute_sql_with_cancellation(&fixture.rr, enforce, vec![], &cancellation)
                    .map(|_| ())
                    .map_err(|error| error.descriptor().sql_state)
            },
            |_| {
                cancellation.cancel();
            },
        );
        let waiting = fixture.waiting();
        fixture.run(&fixture.rc, "COMMIT");
        let owned = fixture.cassie.transaction_unique_waits.has_row_owners();
        let kept = stored(&fixture);
        let repeated = fixture.write(&fixture.rr, enforce);
        (
            (waited, enforced, waiting, owned, kept),
            (repeated, stored(&fixture)),
        )
    });

    // Assert
    let expected = modes.map(|_| {
        (
            (true, Err("57014"), 0, false, rows(&[(1, 1), (2, 0)])),
            (Ok(()), rows(&[(2, 0)])),
        )
    });
    assert_eq!(outcomes, expected);
}
