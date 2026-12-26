//! Open issues about tables that change beside other work: swaps of indexed
//! tables, and schema changes under a `REPEATABLE READ` reader.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

const SWAP: [&str; 4] = [
    "BEGIN",
    "ALTER TABLE t RENAME TO t_old",
    "ALTER TABLE t_new RENAME TO t",
    "DROP TABLE t_old",
];

/// Each kind of index, as the statement that adds it to a table.
const INDEXES: [(&str, &str); 4] = [
    ("unique", "ALTER TABLE {table} ADD UNIQUE (v)"),
    ("btree", "CREATE INDEX {table}_v ON {table} (v)"),
    (
        "fulltext",
        "CREATE INDEX {table}_body ON {table} USING fulltext (body)",
    ),
    (
        "hnsw",
        "CREATE INDEX {table}_e ON {table} USING hnsw (e vector_l2_ops)",
    ),
];

/// Two tables with a primary key and the same kind of index.
fn two_tables(index: &str) -> Vec<String> {
    let mut statements = Vec::new();
    for (table, v) in [("t", 1), ("t_new", 2)] {
        statements.push(format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, v INT, body TEXT, e VECTOR(3))"
        ));
        statements.push(format!(
            "INSERT INTO {table} VALUES (1, {v}, 'alpha', '[1,0,0]')"
        ));
        statements.push(index.replace("{table}", table));
    }
    statements
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn number(value: i64) -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(value)]]
}

/// Refs #2436.
#[test]
fn should_commit_a_swap_of_tables_with_each_kind_of_index() {
    for (kind, index) in INDEXES {
        // Arrange
        let setup = two_tables(index);
        let setup = setup.iter().map(String::as_str).collect::<Vec<_>>();
        let fixture = sql_fixture(&format!("swap-{kind}"), &setup);
        let (cassie, session) = (&fixture.cassie, &fixture.session);
        for statement in SWAP {
            run(cassie, session, statement);
        }

        // Act
        let committed = fixture.execute("COMMIT");

        // Assert
        assert!(committed.is_ok(), "{kind}: {:?}", committed.err());
        assert_eq!(run(cassie, session, "SELECT v FROM t"), number(2), "{kind}");
        assert_eq!(
            fixture
                .error("INSERT INTO t VALUES (1, 3, 'beta', '[0,1,0]')")
                .sql_state(),
            "23505",
            "{kind}"
        );
        assert_eq!(
            run(
                cassie,
                session,
                "SELECT id FROM t WHERE search(body, 'alpha')"
            ),
            number(1),
            "{kind}"
        );
    }
}

/// Refs #2436.
#[test]
fn should_keep_both_tables_of_a_rolled_back_swap_after_a_restart() {
    // Arrange
    let path = crate::support_sql::data_dir("rolled-back-swap");
    let open = || {
        let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("local server");
        cassie.startup().expect("server startup");
        cassie
    };
    {
        let cassie = open();
        let session = cassie.create_session("root", None);
        for statement in [
            "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
            "INSERT INTO t VALUES (1, 1)",
            "CREATE TABLE t_new (id INT PRIMARY KEY, v INT)",
            "INSERT INTO t_new VALUES (1, 2)",
        ]
        .into_iter()
        .chain(SWAP)
        .chain(["ROLLBACK"])
        {
            run(&cassie, &session, statement);
        }
    }

    // Act
    let cassie = open();
    let session = cassie.create_session("root", None);
    let kept =
        ["t", "t_new"].map(|table| run(&cassie, &session, &format!("SELECT v FROM {table}")));

    // Assert
    assert_eq!(kept, [number(1), number(2)]);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2436.
#[test]
fn should_show_a_reader_the_old_rows_or_the_new_rows_during_a_swap() {
    // Arrange
    let fixture = sql_fixture(
        "swap-beside-reader",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
            "INSERT INTO t VALUES (1, 1)",
            "CREATE TABLE t_new (id INT PRIMARY KEY, v INT)",
            "INSERT INTO t_new VALUES (1, 2)",
        ],
    );
    let (cassie, session) = (&fixture.cassie, &fixture.session);
    let reader = cassie.create_session("root", None);
    for statement in SWAP {
        run(cassie, session, statement);
    }

    // Act
    let during = run(cassie, &reader, "SELECT v FROM t");
    let committed = fixture.execute("COMMIT");
    let after = run(cassie, &reader, "SELECT v FROM t");

    // Assert
    assert!(committed.is_ok(), "{:?}", committed.err());
    assert_eq!((during, after), (number(1), number(2)));
}

/// Refs #2405. The rows of the snapshot or a request to retry, never another error.
#[test]
fn should_read_the_snapshot_or_ask_for_a_retry_after_a_column_was_dropped_or_renamed() {
    for change in [
        "ALTER TABLE t DROP COLUMN a",
        "ALTER TABLE t RENAME COLUMN a TO b",
    ] {
        // Arrange
        let fixture = sql_fixture(
            "snapshot-column-change",
            &[
                "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
                "INSERT INTO t VALUES (1, 5)",
            ],
        );
        let (cassie, reader) = (&fixture.cassie, &fixture.session);
        let writer = cassie.create_session("root", None);
        run(cassie, reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        run(cassie, reader, "SELECT 1");
        run(cassie, &writer, change);

        // Act
        let read = fixture.execute("SELECT * FROM t");

        // Assert
        match read {
            Ok(result) => {
                let row = result.rows();
                let new_shape = number(1);
                let old_shape = vec![vec![Value::Int64(1), Value::Int64(5)]];
                assert!(
                    row == new_shape.as_slice() || row == old_shape.as_slice(),
                    "{change}: {row:?}"
                );
            }
            Err(error) => assert_eq!(error.sql_state(), "40001", "{change}: {error}"),
        }
    }
}
