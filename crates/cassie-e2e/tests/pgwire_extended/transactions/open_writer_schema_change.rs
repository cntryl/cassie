//! Two connections: one stages rows, the other changes the table before COMMIT (#2011).

use super::support_pgwire as wire;
use super::support_pgwire_cancel_session::ready_status;
use super::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: [&str; 4] = [
    "CREATE TABLE live (id INT PRIMARY KEY, qty INT NOT NULL)",
    "CREATE TABLE stage (id INT PRIMARY KEY, qty INT NOT NULL)",
    "INSERT INTO live VALUES (1, 10)",
    "INSERT INTO stage VALUES (1, 100)",
];
const INSERT: &str = "INSERT INTO live (id, qty) VALUES (9, 5)";
const UPDATE: &str = "UPDATE live SET qty = 50 WHERE id = 1";

fn rows(rows: &[[&str; 2]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|value| Some((*value).to_owned())).collect())
        .collect()
}

/// What `COMMIT` reported, its transaction status, and the rows of `live` after it.
type Outcome = (Option<String>, Option<u8>, Rows);

/// One connection stages both writes, another runs `changes`, then the first commits.
fn commit_beside(changes: &[&str]) -> Outcome {
    with_wire_fixture(|fixture| async move {
        let mut writer = fixture.connect().await;
        let mut other = fixture.connect().await;
        for sql in SETUP {
            other.rows(sql).await;
        }
        for sql in ["BEGIN", INSERT, UPDATE] {
            writer.rows(sql).await;
        }
        for sql in changes {
            other.rows(sql).await;
        }
        let committed = writer.frames("COMMIT").await;
        (
            wire::error_code(&committed),
            ready_status(&committed),
            other.rows("SELECT * FROM live ORDER BY id").await,
        )
    })
}

fn refused(live: &[[&str; 2]]) -> Outcome {
    (Some("40001".to_owned()), Some(b'I'), rows(live))
}

#[test]
fn should_refuse_a_commit_after_another_connection_changed_the_table() {
    // Arrange
    let cases: [(&[&str], &[[&str; 2]]); 5] = [
        (
            &["ALTER TABLE live RENAME COLUMN qty TO amount"],
            &[["1", "10"]],
        ),
        (
            &[
                "ALTER TABLE live RENAME TO old",
                "ALTER TABLE stage RENAME TO live",
            ],
            &[["1", "100"]],
        ),
        (
            &[
                "BEGIN",
                "ALTER TABLE live RENAME TO old",
                "ALTER TABLE stage RENAME TO live",
                "COMMIT",
            ],
            &[["1", "100"]],
        ),
        (&["TRUNCATE live"], &[]),
        (
            &[
                "DROP TABLE live",
                "CREATE TABLE live (id INT PRIMARY KEY, qty INT NOT NULL)",
            ],
            &[],
        ),
    ];

    // Act
    let outcomes = cases.map(|(changes, _)| commit_beside(changes));

    // Assert
    for ((changes, live), outcome) in cases.iter().zip(outcomes) {
        assert_eq!(outcome, refused(live), "{changes:?}");
    }
}

#[test]
fn should_commit_after_another_connection_changed_an_unrelated_table_or_added_an_index() {
    // Arrange
    let changes = [
        "ALTER TABLE stage RENAME COLUMN qty TO amount",
        "TRUNCATE stage",
        "CREATE INDEX live_qty ON live (qty)",
    ];

    // Act
    let outcomes = changes.map(|change| commit_beside(&[change]));

    // Assert
    let committed: Outcome = (None, Some(b'I'), rows(&[["1", "50"], ["9", "5"]]));
    for (change, outcome) in changes.iter().zip(outcomes) {
        assert_eq!(outcome, committed, "{change}");
    }
}
