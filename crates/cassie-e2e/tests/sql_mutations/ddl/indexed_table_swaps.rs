//! A transaction that gives a table with an index a name for a short time, as a
//! swap of two tables does (#2333). Expected results are PostgreSQL 18.6's.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

const OK: &str = "ok";

const SWAP: [&str; 6] = [
    "BEGIN",
    "ALTER TABLE k1 RENAME TO k_old",
    "ALTER TABLE k2 RENAME TO k1",
    "ALTER TABLE k_old RENAME TO k2",
    "TRUNCATE k2",
    "COMMIT",
];

const TABLES: [&str; 5] = [
    "CREATE TABLE k1 (id INT PRIMARY KEY)",
    "INSERT INTO k1 VALUES (1)",
    "CREATE TABLE k2 (id INT PRIMARY KEY)",
    "INSERT INTO k2 VALUES (2)",
    "INSERT INTO k2 VALUES (3)",
];

/// `ok`, or the SQLSTATE and message that a statement fails with.
fn outcomes(cassie: &Cassie, session: &CassieSession, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| match cassie.execute_sql(session, sql, vec![]) {
            Ok(_) => OK.to_owned(),
            Err(error) => format!("{} {sql}: {error}", error.sql_state()),
        })
        .collect()
}

/// Whether each `INSERT` is accepted, or the SQLSTATE that refuses it.
fn inserts(cassie: &Cassie, session: &CassieSession, statements: &[&str]) -> Vec<String> {
    outcomes(cassie, session, statements)
        .into_iter()
        .map(|outcome| outcome.split(' ').next().unwrap_or_default().to_owned())
        .collect()
}

fn ids(cassie: &Cassie, session: &CassieSession, table: &str) -> Vec<Vec<Value>> {
    let sql = format!("SELECT id FROM {table} ORDER BY id");
    cassie
        .execute_sql(session, &sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn numbers(values: &[i64]) -> Vec<Vec<Value>> {
    values.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

#[test]
fn should_swap_two_tables_with_primary_keys() {
    // Arrange
    let fixture = sql_fixture("indexed-swap", &TABLES);
    let (cassie, session) = (&fixture.cassie, &fixture.session);
    let swap = SWAP
        .into_iter()
        .filter(|sql| !sql.starts_with("TRUNCATE"))
        .collect::<Vec<_>>();

    // Act
    let swapped = outcomes(cassie, session, &swap);

    // Assert
    assert_eq!(swapped, [OK; 5]);
    assert_eq!(ids(cassie, session, "k1"), numbers(&[2, 3]));
    assert_eq!(ids(cassie, session, "k2"), numbers(&[1]));
    assert_eq!(
        inserts(
            cassie,
            session,
            &[
                "INSERT INTO k1 VALUES (2)",
                "INSERT INTO k1 VALUES (1)",
                "INSERT INTO k2 VALUES (1)",
                "INSERT INTO k2 VALUES (2)",
            ],
        ),
        ["23505", OK, "23505", OK]
    );
}

#[test]
fn should_keep_a_truncated_swap_after_a_restart() {
    // Arrange
    let directory = crate::support_catalog_directory::CatalogDirectory::new("indexed-swap-restart");
    let open = || {
        let cassie =
            Cassie::new_with_data_dir_and_config(&directory.0, CassieRuntimeConfig::default())
                .expect("open local Cassie");
        cassie.startup().expect("start local Cassie");
        cassie
    };
    let swapped = {
        let cassie = open();
        let session = cassie.create_session("tester", None);
        assert_eq!(outcomes(&cassie, &session, &TABLES), [OK; 5]);
        outcomes(&cassie, &session, &SWAP)
    };

    // Act
    let cassie = open();
    let session = cassie.create_session("tester", None);

    // Assert
    assert_eq!(swapped, [OK; 6]);
    assert_eq!(ids(&cassie, &session, "k1"), numbers(&[2, 3]));
    assert_eq!(ids(&cassie, &session, "k2"), numbers(&[]));
    assert_eq!(
        inserts(
            &cassie,
            &session,
            &[
                "INSERT INTO k1 VALUES (3)",
                "INSERT INTO k2 VALUES (1)",
                "INSERT INTO k2 VALUES (1)",
            ],
        ),
        ["23505", OK, "23505"]
    );
}

#[test]
fn should_rename_an_indexed_table_back_to_its_first_name() {
    for [first, second] in [["g1", "g2"], ["\"G1\"", "\"g.2\""]] {
        // Arrange
        let create = format!("CREATE TABLE {first} (id INT PRIMARY KEY, v INT)");
        let index = format!("CREATE INDEX \"G_v\" ON {first} (v)");
        let insert = format!("INSERT INTO {first} VALUES (1, 1)");
        let fixture = sql_fixture("indexed-there-and-back", &[&create, &index, &insert]);
        let (cassie, session) = (&fixture.cassie, &fixture.session);

        // Act
        let renamed = outcomes(
            cassie,
            session,
            &[
                "BEGIN",
                &format!("ALTER TABLE {first} RENAME TO {second}"),
                &format!("ALTER TABLE {second} RENAME TO {first}"),
                "COMMIT",
            ],
        );

        // Assert
        assert_eq!(renamed, [OK; 4], "{first}");
        assert_eq!(
            inserts(cassie, session, &[&insert]),
            ["23505"],
            "{first} keeps its key"
        );
        assert_eq!(ids(cassie, session, first), numbers(&[1]), "{first}");
    }
}

#[test]
fn should_drop_an_indexed_table_that_the_same_transaction_renamed() {
    // Arrange
    let fixture = sql_fixture("indexed-rename-drop", &TABLES);
    let (cassie, session) = (&fixture.cassie, &fixture.session);

    // Act
    let dropped = outcomes(
        cassie,
        session,
        &[
            "BEGIN",
            "ALTER TABLE k1 RENAME TO k_old",
            "DROP TABLE k_old",
            "COMMIT",
            "CREATE TABLE k1 (id INT PRIMARY KEY)",
            "INSERT INTO k1 VALUES (1)",
        ],
    );

    // Assert
    assert_eq!(dropped, [OK; 6]);
    assert_eq!(ids(cassie, session, "k1"), numbers(&[1]));
}

// Control: passes without the fix.
#[test]
fn should_keep_both_indexed_tables_when_the_swap_is_rolled_back() {
    // Arrange
    let fixture = sql_fixture("indexed-swap-rollback", &TABLES);
    let (cassie, session) = (&fixture.cassie, &fixture.session);
    let mut swap = SWAP;
    swap[5] = "ROLLBACK";

    // Act
    let outcome = outcomes(cassie, session, &swap);

    // Assert
    assert_eq!(outcome, [OK; 6]);
    assert_eq!(ids(cassie, session, "k1"), numbers(&[1]));
    assert_eq!(ids(cassie, session, "k2"), numbers(&[2, 3]));
}
