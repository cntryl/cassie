//! Behavior around transactions, cached plans, index builds and logins that the write
//! path must keep while it gets cheaper.

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;
use cassie_storage::adapter::{
    document_write_storage_failures_remaining, set_document_write_storage_failures,
    DocumentWriteStorageFailure,
};

fn cassie() -> Cassie {
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("open Cassie");
    cassie.startup().expect("start Cassie");
    cassie
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

/// The SQLSTATE of `sql`, or `ok`.
fn state(cassie: &Cassie, session: &CassieSession, sql: &str) -> String {
    cassie
        .execute_sql(session, sql, vec![])
        .map_or_else(|error| error.sql_state().to_owned(), |_| "ok".to_owned())
}

/// Stages a schema change, lets another session write an unrelated table with `write`,
/// and returns how the `COMMIT` of the change ends.
fn publish_beside(change: &str, write: fn(&Cassie, &CassieSession)) -> String {
    let cassie = cassie();
    let owner = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE accounts (id INT PRIMARY KEY, note TEXT)",
        "CREATE TABLE audit (id INT PRIMARY KEY, k INT)",
        "INSERT INTO audit VALUES (1, 1), (2, 2)",
        "BEGIN",
        change,
    ] {
        run(&cassie, &owner, sql);
    }
    write(&cassie, &cassie.create_session("root", None));
    state(&cassie, &owner, "COMMIT")
}

/// Refs #2106.
#[test]
fn should_publish_a_schema_change_beside_every_kind_of_write() {
    // Arrange
    let writes: [fn(&Cassie, &CassieSession); 4] = [
        |cassie, session| {
            run(cassie, session, "UPDATE audit SET k = 7 WHERE id = 2");
        },
        |cassie, session| {
            run(cassie, session, "DELETE FROM audit WHERE id = 2");
        },
        |cassie, session| {
            run(
                cassie,
                session,
                "INSERT INTO audit VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET k = excluded.k",
            );
        },
        |cassie, session| {
            let statement = CopyStatement {
                table: "audit".into(),
                columns: vec![],
                format: CopyFormat::Csv,
                header: false,
            };
            cassie
                .copy_from_csv_stdin(session, &statement, b"3,3\n")
                .expect("copy one row");
        },
    ];

    // Act
    let outcomes =
        writes.map(|write| publish_beside("ALTER TABLE accounts ADD COLUMN extra INT", write));

    // Assert
    assert_eq!(
        outcomes,
        ["ok", "ok", "ok", "ok"],
        "(update, delete, upsert, copy)"
    );
}

/// Refs #2106. `docs/pgwire-transaction-contract.md` calls the returned values
/// provisional: `COMMIT` repeats the upsert on the row that won.
#[test]
fn should_keep_the_returned_value_provisional_after_a_lost_race() {
    // Arrange
    let cassie = cassie();
    let loser = cassie.create_session("root", None);
    let winner = cassie.create_session("root", None);
    run(&cassie, &loser, "CREATE TABLE counted (k INT, n INT)");
    run(
        &cassie,
        &loser,
        "CREATE UNIQUE INDEX counted_k ON counted (k)",
    );
    run(&cassie, &loser, "BEGIN");

    // Act
    let returned = run(
        &cassie,
        &loser,
        "INSERT INTO counted VALUES (1, 5) \
         ON CONFLICT (k) DO UPDATE SET n = counted.n + excluded.n RETURNING n",
    );
    run(&cassie, &winner, "INSERT INTO counted VALUES (1, 100)");
    run(&cassie, &loser, "COMMIT");
    let stored = run(&cassie, &winner, "SELECT n FROM counted");

    // Assert
    assert_eq!(returned, [[Value::Int64(5)]]);
    assert_eq!(stored, [[Value::Int64(105)]]);
}

/// Refs #2038. A name that is used twice stands for the newest savepoint.
#[test]
fn should_release_only_the_keys_claimed_after_a_repeated_savepoint_name() {
    // Arrange
    let cassie = cassie();
    let owner = cassie.create_session("root", None);
    let other = cassie.create_session("root", None);
    run(&cassie, &owner, "CREATE TABLE claimed (id INT PRIMARY KEY)");
    run(&cassie, &other, "SET statement_timeout = '300ms'");
    for sql in [
        "BEGIN",
        "INSERT INTO claimed VALUES (1)",
        "SAVEPOINT e",
        "INSERT INTO claimed VALUES (2)",
        "SAVEPOINT e",
        "INSERT INTO claimed VALUES (3)",
        "ROLLBACK TO SAVEPOINT e",
    ] {
        run(&cassie, &owner, sql);
    }

    // Act: a key that is still claimed makes the other session wait.
    let outcomes = [1, 2, 3].map(|id| {
        state(
            &cassie,
            &other,
            &format!("INSERT INTO claimed VALUES ({id})"),
        )
    });

    // Assert
    assert_eq!(outcomes, ["57014", "57014", "ok"]);
}

/// Refs #1871.
#[test]
fn should_keep_a_cached_plan_over_staged_rows_as_well_as_a_rolled_back_write() {
    // Arrange
    let cassie = cassie();
    let reader = cassie.create_session("root", None);
    let read = "SELECT name FROM users WHERE id >= 1 ORDER BY id";
    run(
        &cassie,
        &reader,
        "CREATE TABLE users (id INT PRIMARY KEY, name TEXT)",
    );
    run(&cassie, &reader, "INSERT INTO users VALUES (1, 'ann')");
    run(&cassie, &reader, read);
    let name = |name: &str| vec![Value::String(name.to_owned())];

    // Act
    run(&cassie, &reader, "BEGIN");
    run(&cassie, &reader, "INSERT INTO users VALUES (2, 'bob')");
    let staged = run(&cassie, &reader, read);
    run(&cassie, &reader, "ROLLBACK");
    let compiled = cassie.metrics()["plan_cache"]["misses"].clone();
    let rolled_back = run(&cassie, &reader, read);

    // Assert
    assert_eq!(staged, [name("ann"), name("bob")]);
    assert_eq!(rolled_back, [name("ann")]);
    assert_eq!(cassie.metrics()["plan_cache"]["misses"], compiled);
}

/// The wait between retries reaches a few seconds after this many write stalls.
const STALLS: u8 = 30;

/// The retry of a stalled index write ends with the statement. Refs #1775.
#[test]
fn should_stop_retrying_a_stalled_index_build_at_the_statement_timeout() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.embeddings = EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
        model: "deterministic-test".into(),
        dimensions: 3,
    });
    let cassie = Cassie::new_in_memory_with_config(config).expect("open Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("root", None);
    run(
        &cassie,
        &session,
        "CREATE TABLE stalled (id INT PRIMARY KEY, body TEXT, embedding VECTOR(3))",
    );
    run(
        &cassie,
        &session,
        "INSERT INTO stalled VALUES (1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]')",
    );
    run(&cassie, &session, "SET statement_timeout = '200ms'");
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, STALLS);

    // Act
    let outcome = state(
        &cassie,
        &session,
        "CREATE INDEX stalled_embedding ON stalled USING vector (embedding) \
         WITH (source_field = body, metric = l2, index_type = hnsw, m = 16, \
         ef_construction = 64, ef_search = 64)",
    );
    let unconsumed = document_write_storage_failures_remaining();
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 0);

    // Assert
    assert_eq!(outcome, "57014");
    assert!(unconsumed > 0, "every stall was retried after the deadline");
}

/// A cheaper repeated login must not outlive the role it verified. Refs #2072.
#[test]
fn should_refuse_the_next_login_after_a_role_change() {
    // Arrange
    let changes = [
        "ALTER ROLE alice PASSWORD 'rotated-secret'",
        "ALTER ROLE alice NOLOGIN",
        "DROP ROLE alice",
    ];

    // Act
    let outcomes = changes.map(|change| {
        let cassie = cassie();
        let admin = cassie.create_session("root", None);
        run(
            &cassie,
            &admin,
            "CREATE ROLE alice LOGIN PASSWORD 'alice-secret'",
        );
        let login = || {
            cassie
                .authenticate_role("alice", Some("alice-secret"), None)
                .is_ok()
        };
        let before = [login(), login()];
        run(&cassie, &admin, change);
        (before, login())
    });

    // Assert
    assert_eq!(outcomes, [([true, true], false); 3], "{changes:?}");
}
