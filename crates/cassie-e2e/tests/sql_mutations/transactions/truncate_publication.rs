//! A transactional `TRUNCATE` publishes with the rest of its commit (#1920).
//!
//! The truncation is staged as storage ranges, not rows. COMMIT must apply
//! those ranges in the session's database whether or not the transaction also
//! changed rows or the catalog, and whatever commit-time conflict resolution
//! leaves of its pending inserts.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const TENANT: &str = "tenant_1920";

struct DataDirectory(String);

impl Drop for DataDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store(label: &str) -> DataDirectory {
    DataDirectory(super::super::support_sql::data_dir(label))
}

fn open(directory: &DataDirectory) -> Cassie {
    let cassie = Cassie::new_with_data_dir(&directory.0).expect("open local Cassie");
    cassie.startup().expect("start local Cassie");
    cassie
}

fn session(cassie: &Cassie, database: &str) -> CassieSession {
    cassie.create_session("tester", Some(database.to_owned()))
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn ids(cassie: &Cassie, session: &CassieSession, table: &str) -> Vec<Vec<Value>> {
    run(
        cassie,
        session,
        &format!("SELECT id FROM {table} ORDER BY id"),
    )
}

fn id_rows(ids: &[i64]) -> Vec<Vec<Value>> {
    ids.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

/// Creates `victim` (one row) and `claims` (unique `code`) in both databases.
fn seed_both_databases(cassie: &Cassie) {
    let postgres = session(cassie, "postgres");
    run(cassie, &postgres, &format!("CREATE DATABASE {TENANT}"));
    for (database, victim) in [("postgres", 101), (TENANT, 102)] {
        let owner = session(cassie, database);
        for sql in [
            "CREATE SCHEMA dbcase".to_owned(),
            "CREATE TABLE dbcase.victim (id INT PRIMARY KEY)".to_owned(),
            format!("INSERT INTO dbcase.victim VALUES ({victim})"),
            "CREATE TABLE dbcase.claims (id INT PRIMARY KEY, code TEXT)".to_owned(),
            "CREATE UNIQUE INDEX claims_code ON dbcase.claims (code)".to_owned(),
        ] {
            run(cassie, &owner, &sql);
        }
    }
}

/// Reads `(victim ids, claims ids)` in `database` from a fresh session.
fn observed(cassie: &Cassie, database: &str) -> (Vec<Vec<Value>>, Vec<Vec<Value>>) {
    let reader = session(cassie, database);
    (
        ids(cassie, &reader, "dbcase.victim"),
        ids(cassie, &reader, "dbcase.claims"),
    )
}

fn other_database(database: &str) -> (&'static str, i64) {
    if database == "postgres" {
        (TENANT, 102)
    } else {
        ("postgres", 101)
    }
}

/// Rows seen in one database: `(victim ids, claims ids)`.
type Observed = (Vec<Vec<Value>>, Vec<Vec<Value>>);

/// What another session sees after commit and after a clean restart, plus the
/// untouched database's victim rows after restart.
struct Outcome {
    committed: Observed,
    restarted: Observed,
    untouched: Vec<Vec<Value>>,
}

/// Runs `schedule` in `database` after seeding both databases.
fn committed_and_restarted(
    label: &str,
    database: &str,
    schedule: impl FnOnce(&Cassie, &CassieSession),
) -> Outcome {
    let directory = store(label);
    let committed = {
        let cassie = open(&directory);
        seed_both_databases(&cassie);
        let owner = session(&cassie, database);
        schedule(&cassie, &owner);
        observed(&cassie, database)
    };
    let cassie = open(&directory);
    let restarted = observed(&cassie, database);
    let (other, _) = other_database(database);
    let untouched = observed(&cassie, other).0;
    Outcome {
        committed,
        restarted,
        untouched,
    }
}

/// Truncates `victim` in a transaction that also inserts `claims`.
fn truncate_with_claims(label: &str, database: &str, claims: &[i64]) -> Outcome {
    committed_and_restarted(label, database, |cassie, owner| {
        run(cassie, owner, "BEGIN");
        run(cassie, owner, "TRUNCATE TABLE dbcase.victim");
        assert_eq!(ids(cassie, owner, "dbcase.victim"), id_rows(&[]));
        for id in claims {
            run(
                cassie,
                owner,
                &format!("INSERT INTO dbcase.claims VALUES ({id}, 'code-{id}')"),
            );
        }
        run(cassie, owner, "COMMIT");
    })
}

/// A competing transaction claims `shared` first. The truncating transaction
/// proposes `shared` plus `extra` with `ON CONFLICT DO NOTHING`, so commit-time
/// resolution leaves `extra.len()` pending inserts.
fn truncate_with_resolved_conflict(label: &str, database: &str, extra: &[i64]) -> Outcome {
    committed_and_restarted(label, database, |cassie, owner| {
        let competitor = session(cassie, database);
        run(cassie, &competitor, "BEGIN");
        run(cassie, owner, "BEGIN");
        run(
            cassie,
            &competitor,
            "INSERT INTO dbcase.claims VALUES (1, 'shared') ON CONFLICT DO NOTHING",
        );
        run(cassie, owner, "TRUNCATE TABLE dbcase.victim");
        run(
            cassie,
            owner,
            "INSERT INTO dbcase.claims VALUES (2, 'shared') ON CONFLICT DO NOTHING",
        );
        for id in extra {
            run(
                cassie,
                owner,
                &format!(
                    "INSERT INTO dbcase.claims VALUES ({id}, 'code-{id}') \
                     ON CONFLICT DO NOTHING"
                ),
            );
        }
        run(cassie, &competitor, "COMMIT");
        run(cassie, owner, "COMMIT");
    })
}

/// The victim is empty with exactly `claims`, after commit and restart, and
/// the other database keeps its victim row.
fn assert_truncated(outcome: &Outcome, database: &str, claims: &[i64]) {
    let expected = (id_rows(&[]), id_rows(claims));
    assert_eq!(outcome.committed, expected, "{database}: after commit");
    assert_eq!(outcome.restarted, expected, "{database}: after restart");
    let (other, other_victim) = other_database(database);
    assert_eq!(
        outcome.untouched,
        id_rows(&[other_victim]),
        "{other} must keep its victim row"
    );
}

/// Nothing was published: the victim row remains and `claims` are the only claims.
fn assert_unchanged(outcome: &Outcome, victim: i64, claims: &[i64]) {
    let expected = (id_rows(&[victim]), id_rows(claims));
    assert_eq!(outcome.committed, expected, "after commit");
    assert_eq!(outcome.restarted, expected, "after restart");
}

#[test]
fn should_commit_a_lone_transactional_truncate_in_the_default_database() {
    // Arrange
    let database = "postgres";

    // Act
    let outcome = truncate_with_claims("truncate_1920_lone_default", database, &[]);

    // Assert
    assert_truncated(&outcome, database, &[]);
}

#[test]
fn should_commit_a_lone_transactional_truncate_in_a_second_database() {
    // Arrange
    let database = TENANT;

    // Act
    let outcome = truncate_with_claims("truncate_1920_lone_tenant", database, &[]);

    // Assert
    assert_truncated(&outcome, database, &[]);
}

#[test]
fn should_commit_a_transactional_truncate_with_another_write_in_the_default_database() {
    // Arrange
    let database = "postgres";

    // Act
    let outcome = truncate_with_claims("truncate_1920_write_default", database, &[3]);

    // Assert
    assert_truncated(&outcome, database, &[3]);
}

#[test]
fn should_commit_a_transactional_truncate_with_another_write_in_a_second_database() {
    // Arrange
    let database = TENANT;

    // Act
    let outcome = truncate_with_claims("truncate_1920_write_tenant", database, &[3]);

    // Assert
    assert_truncated(&outcome, database, &[3]);
}

#[test]
fn should_keep_a_truncate_when_conflict_resolution_leaves_no_insert_in_the_default_database() {
    // Arrange
    let database = "postgres";

    // Act
    let outcome = truncate_with_resolved_conflict("truncate_1920_conflict0_default", database, &[]);

    // Assert
    assert_truncated(&outcome, database, &[1]);
}

#[test]
fn should_keep_a_truncate_when_conflict_resolution_leaves_no_insert_in_a_second_database() {
    // Arrange
    let database = TENANT;

    // Act
    let outcome = truncate_with_resolved_conflict("truncate_1920_conflict0_tenant", database, &[]);

    // Assert
    assert_truncated(&outcome, database, &[1]);
}

#[test]
fn should_keep_a_truncate_when_conflict_resolution_leaves_one_insert_in_the_default_database() {
    // Arrange
    let database = "postgres";

    // Act
    let outcome =
        truncate_with_resolved_conflict("truncate_1920_conflict1_default", database, &[3]);

    // Assert
    assert_truncated(&outcome, database, &[1, 3]);
}

#[test]
fn should_keep_a_truncate_when_conflict_resolution_leaves_one_insert_in_a_second_database() {
    // Arrange
    let database = TENANT;

    // Act
    let outcome = truncate_with_resolved_conflict("truncate_1920_conflict1_tenant", database, &[3]);

    // Assert
    assert_truncated(&outcome, database, &[1, 3]);
}

#[test]
fn should_restore_truncated_rows_on_rollback_in_a_second_database() {
    // Arrange
    let outcome =
        committed_and_restarted("truncate_1920_rollback_tenant", TENANT, |cassie, owner| {
            run(cassie, owner, "BEGIN");
            run(cassie, owner, "TRUNCATE TABLE dbcase.victim");
            run(
                cassie,
                owner,
                "INSERT INTO dbcase.claims VALUES (3, 'code-3')",
            );

            // Act
            run(cassie, owner, "ROLLBACK");
        });

    // Assert
    assert_unchanged(&outcome, 102, &[]);
}

#[test]
fn should_restore_truncated_rows_on_savepoint_rollback_in_a_second_database() {
    // Arrange
    let outcome =
        committed_and_restarted("truncate_1920_savepoint_tenant", TENANT, |cassie, owner| {
            run(cassie, owner, "BEGIN");
            run(
                cassie,
                owner,
                "INSERT INTO dbcase.claims VALUES (3, 'code-3')",
            );
            run(cassie, owner, "SAVEPOINT before_truncate");
            run(cassie, owner, "TRUNCATE TABLE dbcase.victim");

            // Act
            run(cassie, owner, "ROLLBACK TO SAVEPOINT before_truncate");
            run(cassie, owner, "COMMIT");
        });

    // Assert
    assert_unchanged(&outcome, 102, &[3]);
}

#[test]
fn should_publish_neither_the_truncate_nor_the_write_after_a_failed_statement() {
    // Arrange
    let outcome =
        committed_and_restarted("truncate_1920_atomic_tenant", TENANT, |cassie, owner| {
            run(cassie, owner, "BEGIN");
            run(cassie, owner, "TRUNCATE TABLE dbcase.victim");
            run(
                cassie,
                owner,
                "INSERT INTO dbcase.claims VALUES (3, 'code-3')",
            );
            let duplicate = cassie.execute_sql(
                owner,
                "INSERT INTO dbcase.claims VALUES (3, 'again')",
                vec![],
            );
            assert!(
                duplicate.is_err(),
                "the duplicate key must fail the statement"
            );

            // Act
            let _ = cassie.execute_sql(owner, "COMMIT", vec![]);
        });

    // Assert
    assert_unchanged(&outcome, 102, &[]);
}

#[test]
fn should_restart_identity_with_another_write_in_a_second_database() {
    // Arrange
    let directory = store("truncate_1920_restart_identity_tenant");
    let inside = {
        let cassie = open(&directory);
        seed_both_databases(&cassie);
        let owner = session(&cassie, TENANT);
        run(
            &cassie,
            &owner,
            "CREATE TABLE dbcase.serials (id SERIAL PRIMARY KEY, n INT)",
        );
        run(
            &cassie,
            &owner,
            "INSERT INTO dbcase.serials (n) VALUES (1), (2)",
        );

        // Act
        run(&cassie, &owner, "BEGIN");
        run(&cassie, &owner, "TRUNCATE dbcase.serials RESTART IDENTITY");
        run(
            &cassie,
            &owner,
            "INSERT INTO dbcase.claims VALUES (3, 'code-3')",
        );
        let inside = run(
            &cassie,
            &owner,
            "INSERT INTO dbcase.serials (n) VALUES (9) RETURNING id",
        );
        run(&cassie, &owner, "COMMIT");
        inside
    };
    let cassie = open(&directory);
    let reader = session(&cassie, TENANT);
    let next = run(
        &cassie,
        &reader,
        "INSERT INTO dbcase.serials (n) VALUES (10) RETURNING id",
    );

    // Assert
    assert_eq!(inside, id_rows(&[1]));
    assert_eq!(next, id_rows(&[2]));
    assert_eq!(ids(&cassie, &reader, "dbcase.serials"), id_rows(&[1, 2]));
    assert_eq!(ids(&cassie, &reader, "dbcase.claims"), id_rows(&[3]));
}

/// The commit result, the rows read after a restart, and the other
/// database's victim rows.
type DdlOutcome = (Result<(), String>, Vec<Vec<Value>>, Vec<Vec<Value>>);

/// Truncates `victim`, then runs `ddl` in the same transaction and commits.
/// Returns the commit result and the rows `reader` sees after a restart.
fn truncate_then_ddl(label: &str, database: &str, ddl: &[&str], reader: &str) -> DdlOutcome {
    let directory = store(label);
    let committed = {
        let cassie = open(&directory);
        seed_both_databases(&cassie);
        let owner = session(&cassie, database);
        run(&cassie, &owner, "BEGIN");
        run(&cassie, &owner, "TRUNCATE TABLE dbcase.victim");
        for sql in ddl {
            run(&cassie, &owner, sql);
        }
        cassie
            .execute_sql(&owner, "COMMIT", vec![])
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    let cassie = open(&directory);
    let rows = run(&cassie, &session(&cassie, database), reader);
    let (other, _) = other_database(database);
    let untouched = observed(&cassie, other).0;
    (committed, rows, untouched)
}

fn assert_truncate_then_drop(label: &str, database: &str) {
    let (committed, tables, untouched) = truncate_then_ddl(
        label,
        database,
        &["DROP TABLE dbcase.victim"],
        "SELECT count(*) FROM information_schema.tables \
         WHERE table_schema = 'dbcase' AND table_name = 'victim'",
    );
    let (_, other_victim) = other_database(database);

    committed.expect("TRUNCATE then DROP TABLE commits");
    assert_eq!(tables, vec![vec![Value::Int64(0)]]);
    assert_eq!(untouched, id_rows(&[other_victim]));
}

fn assert_truncate_then_add_column(label: &str, database: &str) {
    let (committed, rows, untouched) = truncate_then_ddl(
        label,
        database,
        &[
            "ALTER TABLE dbcase.victim ADD COLUMN note TEXT",
            "INSERT INTO dbcase.victim VALUES (7, 'x')",
        ],
        "SELECT id, note FROM dbcase.victim ORDER BY id",
    );
    let (_, other_victim) = other_database(database);

    committed.expect("TRUNCATE then ADD COLUMN commits");
    assert_eq!(
        rows,
        vec![vec![Value::Int64(7), Value::String("x".to_owned())]]
    );
    assert_eq!(untouched, id_rows(&[other_victim]));
}

#[test]
fn should_commit_a_truncate_followed_by_drop_table_in_the_default_database() {
    // Arrange / Act / Assert
    assert_truncate_then_drop("truncate_1923_drop_default", "postgres");
}

#[test]
fn should_commit_a_truncate_followed_by_drop_table_in_a_second_database() {
    // Arrange / Act / Assert
    assert_truncate_then_drop("truncate_1923_drop_tenant", TENANT);
}

#[test]
fn should_commit_a_truncate_followed_by_add_column_in_the_default_database() {
    // Arrange / Act / Assert
    assert_truncate_then_add_column("truncate_1923_add_column_default", "postgres");
}

#[test]
fn should_commit_a_truncate_followed_by_add_column_in_a_second_database() {
    // Arrange / Act / Assert
    assert_truncate_then_add_column("truncate_1923_add_column_tenant", TENANT);
}
