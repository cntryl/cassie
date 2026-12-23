//! COMMIT publishes staged rows only into the table they were staged for (#2011).
//!
//! A transaction holds no table lock, so another session can alter, replace or
//! truncate a table between the write and COMMIT. `PostgreSQL` makes that
//! session wait. Cassie fails the commit with `40001` and publishes nothing.

use cassie::app::{Cassie, CassieSession};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

const KEYED: &str = "id INT PRIMARY KEY, qty INT NOT NULL, note TEXT";
const KEYLESS: &str = "id INT, qty INT NOT NULL, note TEXT";

const INSERT: &str = "INSERT INTO live (id, qty) VALUES (9, 5)";
const UPDATE: &str = "UPDATE live SET qty = 50 WHERE id = 1";
const DELETE: &str = "DELETE FROM live WHERE id = 1";
const UPSERT: &str = "INSERT INTO live (id, qty) VALUES (1, 50) \
     ON CONFLICT (id) DO UPDATE SET qty = EXCLUDED.qty";
/// Upserts of a key that no committed row has, so they stage a proposed row.
const NEW_ROW_UPSERTS: [&str; 2] = [
    "INSERT INTO live (id, qty) VALUES (9, 5) ON CONFLICT (id) DO UPDATE SET qty = EXCLUDED.qty",
    "INSERT INTO live (id, qty) VALUES (9, 5) ON CONFLICT (id) DO NOTHING",
];
const WRITES: [&str; 3] = [INSERT, UPDATE, DELETE];

const REPEATABLE_READ: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";
const RENAME_COLUMN: &str = "ALTER TABLE live RENAME COLUMN qty TO amount";
const SWAP: [&str; 2] = [
    "ALTER TABLE live RENAME TO retired",
    "ALTER TABLE stage RENAME TO live",
];
const SWAP_IN_ONE_TRANSACTION: [&str; 4] = ["BEGIN", SWAP[0], SWAP[1], "COMMIT"];

fn cassie(columns: &str) -> Cassie {
    let cassie = super::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let owner = session(&cassie);
    for table in ["live", "stage", "audit"] {
        run(
            &cassie,
            &owner,
            &format!("CREATE TABLE {table} ({columns})"),
        );
    }
    for sql in [
        "INSERT INTO live VALUES (1, 10, 'a'), (2, 20, 'b')",
        "INSERT INTO stage VALUES (1, 100, 'c'), (2, 200, 'd')",
    ] {
        run(&cassie, &owner, sql);
    }
    cassie
}

fn session(cassie: &Cassie) -> CassieSession {
    cassie.create_session("tester", None)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn run_all(cassie: &Cassie, session: &CassieSession, statements: &[&str]) {
    for sql in statements {
        run(cassie, session, sql);
    }
}

fn commit(cassie: &Cassie, session: &CassieSession) -> &'static str {
    cassie
        .execute_sql(session, "COMMIT", vec![])
        .map_or_else(|error| error.sql_state(), |_| "ok")
}

/// Every table a case can leave behind, or `None` where it does not exist.
fn contents(cassie: &Cassie) -> Vec<Option<Vec<Vec<Value>>>> {
    let reader = session(cassie);
    ["live", "stage", "retired", "audit"]
        .iter()
        .map(|table| {
            cassie
                .execute_sql(
                    &reader,
                    &format!("SELECT * FROM {table} ORDER BY id"),
                    vec![],
                )
                .ok()
                .map(|result| result.rows().to_vec())
        })
        .collect()
}

/// Stages `writes`, applies `changes` in another session, then commits.
/// Returns the commit's SQLSTATE and whether every table kept its rows.
fn commit_after(columns: &str, writes: &[&str], changes: &[&str]) -> (&'static str, bool) {
    let cassie = cassie(columns);
    let open_session = session(&cassie);
    run_all(&cassie, &open_session, writes);
    run_all(&cassie, &session(&cassie), changes);
    let before = contents(&cassie);
    let state = commit(&cassie, &open_session);
    (state, contents(&cassie) == before)
}

/// The cases that did not end in `40001` with every table unchanged.
fn not_refused(columns: &[&str], writes: &[&str], changes: &[&[&str]]) -> Vec<String> {
    let mut wrong = Vec::new();
    for &definition in columns {
        for &write in writes {
            for &change in changes {
                let (state, unchanged) = commit_after(definition, &["BEGIN", write], change);
                if state != "40001" || !unchanged {
                    wrong.push(format!(
                        "({definition}) {write} / {change:?}: {state}, unchanged: {unchanged}"
                    ));
                }
            }
        }
    }
    wrong
}

fn none() -> Vec<String> {
    Vec::new()
}

fn int_rows(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Value::Int64(*value)).collect())
        .collect()
}

#[test]
fn should_refuse_a_commit_after_another_session_renamed_a_written_column() {
    // Arrange
    let changes: [&[&str]; 1] = [&[RENAME_COLUMN]];

    // Act
    let wrong = not_refused(&[KEYED, KEYLESS], &WRITES, &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_a_commit_after_another_session_swapped_the_table() {
    // Arrange
    let changes: [&[&str]; 2] = [&SWAP, &SWAP_IN_ONE_TRANSACTION];

    // Act
    let wrong = not_refused(&[KEYED, KEYLESS], &WRITES, &changes);
    let upserts = not_refused(&[KEYED], &[UPSERT], &changes);

    // Assert
    assert_eq!(wrong, none());
    assert_eq!(upserts, none());
}

#[test]
fn should_refuse_a_commit_after_another_session_changed_the_column_layout() {
    // Arrange
    let changes: [&[&str]; 4] = [
        &["ALTER TABLE live ADD COLUMN extra INT DEFAULT 7"],
        &["ALTER TABLE live ADD COLUMN extra INT NOT NULL DEFAULT 7"],
        &["ALTER TABLE live DROP COLUMN qty"],
        &["ALTER TABLE live ALTER COLUMN qty TYPE BIGINT USING qty::BIGINT"],
    ];

    // Act
    let wrong = not_refused(&[KEYED], &WRITES, &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_a_commit_after_another_session_truncated_the_table() {
    // Arrange
    let changes: [&[&str]; 2] = [
        &["TRUNCATE TABLE live"],
        &["BEGIN", "TRUNCATE TABLE live", "COMMIT"],
    ];

    // Act
    let wrong = not_refused(&[KEYED, KEYLESS], &WRITES, &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_a_new_upserted_row_after_another_session_changed_the_table() {
    // Arrange
    let changes: [&[&str]; 4] = [
        &[RENAME_COLUMN],
        &SWAP,
        &["ALTER TABLE live ADD COLUMN extra INT DEFAULT 7"],
        &["TRUNCATE TABLE live"],
    ];

    // Act
    let wrong = not_refused(&[KEYED], &NEW_ROW_UPSERTS, &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_a_commit_after_another_session_dropped_or_recreated_the_table() {
    // Arrange
    let recreate = format!("CREATE TABLE live ({KEYED})");
    // A row with key 1 comes with the renamed table: an INSERT of that key into
    // the new table waits for the open writer, whose claim names only `live`.
    let changes: [&[&str]; 3] = [
        &["DROP TABLE live"],
        &[
            "DROP TABLE live",
            &recreate,
            "INSERT INTO live VALUES (3, 1000, 'new')",
        ],
        &["DROP TABLE live", "ALTER TABLE stage RENAME TO live"],
    ];

    // Act
    let wrong = not_refused(&[KEYED, KEYLESS], &WRITES, &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_rows_that_break_a_rule_another_session_added() {
    // Arrange
    let changes: [&[&str]; 2] = [
        &["ALTER TABLE live ADD CONSTRAINT live_qty CHECK (qty > 8)"],
        &["ALTER TABLE live ALTER COLUMN note SET NOT NULL"],
    ];

    // Act
    let wrong = not_refused(&[KEYED], &[INSERT], &changes);

    // Assert
    assert_eq!(wrong, none());
}

#[test]
fn should_refuse_a_repeatable_read_commit_after_a_foreign_change() {
    // Arrange
    let changes: [&[&str]; 4] = [
        &[RENAME_COLUMN],
        &["ALTER TABLE live ADD COLUMN extra INT DEFAULT 7"],
        &["TRUNCATE TABLE live"],
        &SWAP,
    ];

    // Act
    let outcomes = changes
        .map(|change| WRITES.map(|write| commit_after(KEYED, &[REPEATABLE_READ, write], change)));

    // Assert
    assert_eq!(outcomes, [[("40001", true); 3]; 4]);
}

#[test]
fn should_refuse_a_repeatable_read_write_of_rows_truncated_after_its_snapshot() {
    // Arrange
    let writes = [UPDATE, DELETE];

    // Act
    let outcomes = writes.map(|write| {
        let cassie = cassie(KEYED);
        let open_session = session(&cassie);
        run_all(
            &cassie,
            &open_session,
            &[REPEATABLE_READ, "SELECT * FROM live"],
        );
        run(&cassie, &session(&cassie), "TRUNCATE TABLE live");
        let written = cassie.execute_sql(&open_session, write, vec![]);
        // Refusing the statement is as good as refusing COMMIT, which then
        // ends the failed transaction.
        let state = written.map_or_else(
            |error| {
                run(&cassie, &open_session, "ROLLBACK");
                error.sql_state()
            },
            |_| commit(&cassie, &open_session),
        );
        (state, run(&cassie, &open_session, "SELECT * FROM live"))
    });

    // Assert
    assert_eq!(
        outcomes,
        [("40001", int_rows(&[])), ("40001", int_rows(&[]))]
    );
}

#[test]
fn should_refuse_copied_rows_after_another_session_swapped_the_table() {
    // Arrange
    let cassie = cassie(KEYED);
    let writer = session(&cassie);
    run(&cassie, &writer, "BEGIN");
    cassie
        .copy_from_csv_stdin(
            &writer,
            &CopyStatement {
                table: "live".to_owned(),
                columns: vec!["id".to_owned(), "qty".to_owned()],
                format: CopyFormat::Csv,
                header: false,
            },
            b"9,5\n",
        )
        .expect("stage the copied row");
    run_all(&cassie, &session(&cassie), &SWAP);
    let before = contents(&cassie);

    // Act
    let state = commit(&cassie, &writer);

    // Assert
    assert_eq!(state, "40001");
    assert_eq!(contents(&cassie), before);
}

#[test]
fn should_publish_no_table_when_one_of_the_written_tables_changed() {
    // Arrange
    let writes = ["BEGIN", "INSERT INTO audit (id, qty) VALUES (1, 1)", INSERT];

    // Act
    let outcome = commit_after(KEYED, &writes, &[RENAME_COLUMN]);

    // Assert
    assert_eq!(outcome, ("40001", true));
}

#[test]
fn should_refuse_earlier_rows_when_a_later_statement_saw_the_new_layout() {
    // Arrange
    let cassie = cassie(KEYED);
    let writer = session(&cassie);
    run_all(&cassie, &writer, &["BEGIN", INSERT]);
    run(&cassie, &session(&cassie), RENAME_COLUMN);
    let before = contents(&cassie);

    // Act
    run(
        &cassie,
        &writer,
        "INSERT INTO live (id, amount) VALUES (10, 6)",
    );
    let state = commit(&cassie, &writer);

    // Assert
    assert_eq!(state, "40001");
    assert_eq!(contents(&cassie), before);
}

#[test]
fn should_refuse_a_commit_that_also_publishes_its_own_schema_change() {
    // Arrange
    let own_changes = [
        "CREATE TABLE fresh (id INT PRIMARY KEY)",
        "ALTER TABLE live ADD COLUMN flag INT DEFAULT 3",
        "CREATE TABLE IF NOT EXISTS audit (id INT PRIMARY KEY)",
    ];

    // Act
    let outcomes = own_changes.map(|own_change| {
        let cassie = cassie(KEYED);
        let writer = session(&cassie);
        run_all(&cassie, &writer, &["BEGIN", INSERT]);
        run(&cassie, &session(&cassie), RENAME_COLUMN);
        let before = contents(&cassie);
        run(&cassie, &writer, own_change);
        let state = commit(&cassie, &writer);
        (state, contents(&cassie) == before)
    });

    // Assert
    assert_eq!(outcomes, [("40001", true); 3]);
}

#[test]
fn should_refuse_a_commit_after_a_schema_transaction_met_a_swapped_table() {
    // Arrange
    let cassie = cassie(KEYED);
    let altering = session(&cassie);
    let swapping = session(&cassie);
    let writer = session(&cassie);
    for column in ["a", "b", "c"] {
        let sql = format!("ALTER TABLE stage ADD COLUMN {column} INT");
        run(&cassie, &swapping, &sql);
    }
    // This transaction keeps its own catalog while storage already has the
    // other table, with its higher schema version, under the name `live`.
    let alter = |sql: &str| {
        cassie
            .execute_sql(&altering, sql, vec![])
            .map_or_else(|error| error.sql_state(), |_| "ok")
    };
    let mut altered = vec![
        alter("BEGIN"),
        alter("ALTER TABLE live ALTER COLUMN note SET DEFAULT 'a'"),
    ];
    run_all(&cassie, &swapping, &SWAP_IN_ONE_TRANSACTION);
    altered.push(alter("ALTER TABLE live ALTER COLUMN note SET DEFAULT 'b'"));
    run_all(
        &cassie,
        &swapping,
        &[
            "BEGIN",
            "ALTER TABLE live RENAME TO stage",
            "ALTER TABLE retired RENAME TO live",
            "COMMIT",
        ],
    );
    altered.push(alter("COMMIT"));
    run_all(
        &cassie,
        &writer,
        &["BEGIN", "UPDATE live SET note = 'x' WHERE id = 1"],
    );
    run(
        &cassie,
        &swapping,
        "ALTER TABLE live RENAME COLUMN note TO remark",
    );
    let before = contents(&cassie);

    // Act
    let state = commit(&cassie, &writer);

    // Assert
    assert_eq!(state, "40001", "the schema transaction ended {altered:?}");
    assert_eq!(contents(&cassie), before);
}

#[test]
fn should_keep_the_first_target_when_a_savepoint_is_rolled_back() {
    // Arrange
    let cassie = cassie(KEYED);
    let writer = session(&cassie);
    run_all(&cassie, &writer, &["BEGIN", INSERT, "SAVEPOINT s", UPDATE]);
    run(&cassie, &session(&cassie), RENAME_COLUMN);
    let before = contents(&cassie);

    // Act
    run(&cassie, &writer, "ROLLBACK TO SAVEPOINT s");
    let state = commit(&cassie, &writer);

    // Assert
    assert_eq!(state, "40001");
    assert_eq!(contents(&cassie), before);
}

#[test]
fn should_accept_a_retry_after_a_refused_commit() {
    // Arrange
    let cassie = cassie(KEYED);
    let writer = session(&cassie);
    run_all(&cassie, &writer, &["BEGIN", UPDATE]);
    run_all(&cassie, &session(&cassie), &SWAP);

    // Act
    let refused = commit(&cassie, &writer);
    run_all(&cassie, &writer, &["BEGIN", UPDATE]);
    let retried = commit(&cassie, &writer);

    // Assert
    assert_eq!((refused, retried), ("40001", "ok"));
    assert_eq!(
        run(
            &cassie,
            &writer,
            "SELECT live.qty, retired.qty FROM live JOIN retired ON live.id = retired.id \
             WHERE live.id = 1",
        ),
        int_rows(&[&[50, 10]])
    );
}

#[test]
fn should_commit_after_another_session_changed_an_unrelated_table() {
    // Arrange
    let changes = [
        RENAME_COLUMN.replace("live", "stage"),
        "ALTER TABLE stage RENAME TO retired".to_owned(),
        "TRUNCATE TABLE stage".to_owned(),
        "DROP TABLE stage".to_owned(),
        "CREATE TABLE fresh (id INT PRIMARY KEY)".to_owned(),
    ];

    // Act
    let outcomes = changes
        .iter()
        .map(|change| {
            let cassie = cassie(KEYED);
            let writer = session(&cassie);
            run_all(&cassie, &writer, &["BEGIN", INSERT, UPDATE]);
            run(&cassie, &session(&cassie), change);
            let state = commit(&cassie, &writer);
            let rows = run(&cassie, &writer, "SELECT id, qty FROM live ORDER BY id");
            (state, rows)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = ("ok", int_rows(&[&[1, 50], &[2, 20], &[9, 5]]));
    assert_eq!(outcomes, vec![expected; changes.len()]);
}

#[test]
fn should_commit_after_another_session_made_a_harmless_change_to_the_table() {
    // Arrange
    let changes = [
        "CREATE INDEX live_qty ON live (qty)",
        "CREATE UNIQUE INDEX live_qty ON live (qty)",
        "ALTER TABLE live ALTER COLUMN qty SET DEFAULT 3",
        "ALTER TABLE live ALTER COLUMN qty DROP NOT NULL",
    ];

    // Act
    let outcomes = changes.map(|change| {
        let cassie = cassie(KEYED);
        let writer = session(&cassie);
        run_all(&cassie, &writer, &["BEGIN", INSERT, UPDATE]);
        run(&cassie, &session(&cassie), change);
        let state = commit(&cassie, &writer);
        let found = run(&cassie, &writer, "SELECT id FROM live WHERE qty = 5");
        let moved = run(&cassie, &writer, "SELECT id FROM live WHERE qty = 50");
        let left = run(&cassie, &writer, "SELECT id FROM live WHERE qty = 10");
        (state, found, moved, left)
    });

    // Assert
    for (change, outcome) in changes.iter().zip(outcomes) {
        let expected = ("ok", int_rows(&[&[9]]), int_rows(&[&[1]]), int_rows(&[]));
        assert_eq!(outcome, expected, "{change}");
    }
}

#[test]
fn should_enforce_a_unique_index_another_session_added_before_commit() {
    // Arrange
    let writes = ["BEGIN", "INSERT INTO live (id, qty) VALUES (9, 20)"];

    // Act
    let outcome = commit_after(
        KEYED,
        &writes,
        &["CREATE UNIQUE INDEX live_qty ON live (qty)"],
    );

    // Assert
    assert_eq!(outcome, ("23505", true));
}

#[test]
fn should_enforce_a_foreign_key_another_session_added_before_commit() {
    // Arrange
    let change = "ALTER TABLE live ADD CONSTRAINT staged FOREIGN KEY (id) REFERENCES stage (id)";

    // Act
    let outcome = commit_after(KEYED, &["BEGIN", INSERT], &[change]);

    // Assert
    assert_eq!(outcome, ("23503", true));
}

#[test]
fn should_commit_rows_first_staged_after_the_foreign_change() {
    // Arrange
    let cassie = cassie(KEYED);
    let writer = session(&cassie);
    run_all(
        &cassie,
        &writer,
        &["BEGIN", "SELECT id FROM live", "SAVEPOINT s", INSERT],
    );
    run_all(
        &cassie,
        &session(&cassie),
        &["TRUNCATE TABLE live", RENAME_COLUMN],
    );

    // Act
    run_all(
        &cassie,
        &writer,
        &[
            "ROLLBACK TO SAVEPOINT s",
            "INSERT INTO live (id, amount) VALUES (10, 6)",
        ],
    );
    let state = commit(&cassie, &writer);

    // Assert
    assert_eq!(state, "ok");
    assert_eq!(
        run(&cassie, &writer, "SELECT id, amount FROM live"),
        int_rows(&[&[10, 6]])
    );
}

/// Statements of one transaction, a query after COMMIT and its integer rows.
type SchemaCase<'a> = (&'a [&'a str], &'a str, &'a [&'a [i64]]);

#[test]
fn should_commit_beside_the_schema_changes_of_the_same_transaction() {
    // Arrange
    let next = "INSERT INTO live (id, qty) VALUES (10, 6)";
    let recreate = format!("CREATE TABLE live ({KEYED})");
    let cases: [SchemaCase; 7] = [
        (
            &[
                INSERT,
                RENAME_COLUMN,
                "INSERT INTO live (id, amount) VALUES (10, 6)",
            ],
            "SELECT id, amount FROM live ORDER BY id",
            &[&[1, 10], &[2, 20], &[9, 5], &[10, 6]],
        ),
        (
            &[INSERT, "ALTER TABLE live ADD COLUMN extra INT DEFAULT 7"],
            "SELECT id, extra FROM live ORDER BY id",
            &[&[1, 7], &[2, 7], &[9, 7]],
        ),
        (
            &[
                INSERT,
                "ALTER TABLE live RENAME TO retired",
                "INSERT INTO retired (id, qty) VALUES (10, 6)",
            ],
            "SELECT id, qty FROM retired ORDER BY id",
            &[&[1, 10], &[2, 20], &[9, 5], &[10, 6]],
        ),
        (
            &[INSERT, SWAP[0], SWAP[1], next],
            "SELECT id, qty FROM live UNION ALL SELECT id, qty FROM retired ORDER BY qty",
            &[&[9, 5], &[10, 6], &[1, 10], &[2, 20], &[1, 100], &[2, 200]],
        ),
        (
            &[INSERT, "TRUNCATE TABLE live", next],
            "SELECT id, qty FROM live",
            &[&[10, 6]],
        ),
        (
            &[INSERT, "DROP TABLE live", &recreate, next],
            "SELECT id, qty FROM live",
            &[&[10, 6]],
        ),
        (
            &[
                INSERT,
                "SAVEPOINT s",
                "ALTER TABLE live DROP COLUMN note",
                "ROLLBACK TO SAVEPOINT s",
                next,
            ],
            "SELECT id, qty FROM live ORDER BY id",
            &[&[1, 10], &[2, 20], &[9, 5], &[10, 6]],
        ),
    ];

    for (statements, query, expected) in cases {
        let cassie = cassie(KEYED);
        let writer = session(&cassie);
        run(&cassie, &writer, "BEGIN");
        run_all(&cassie, &writer, statements);

        // Act
        let state = commit(&cassie, &writer);

        // Assert
        assert_eq!(state, "ok", "{statements:?}");
        assert_eq!(
            run(&cassie, &session(&cassie), query),
            int_rows(expected),
            "{statements:?}"
        );
    }
}
