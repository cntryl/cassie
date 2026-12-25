//! `ALTER TABLE ... ADD` of a constraint without a name and `RENAME CONSTRAINT`
//! (#2198). Names and SQLSTATEs are PostgreSQL 18.6's.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const OK: &str = "ok";

/// The constraints of the table `u` that the cases declare or rename.
const NAMES: &str = "SELECT conname FROM pg_constraint \
     WHERE contype <> 'n' AND conname NOT LIKE 'p%' ORDER BY conname";
const INDEXES: &str = "SELECT indexname FROM pg_indexes WHERE tablename = 'u' ORDER BY indexname";

/// A table with one constraint of each kind, and the table that it references.
const EVERY_KIND: [&str; 2] = [
    "CREATE TABLE p (id INT PRIMARY KEY)",
    "CREATE TABLE u (id INT PRIMARY KEY, a INT CONSTRAINT ua UNIQUE, \
     b INT CONSTRAINT ub CHECK (b > 0), c INT CONSTRAINT uc REFERENCES p (id), \
     d INT, CONSTRAINT ud UNIQUE (d, b))",
];

/// Renames the constraints of [`EVERY_KIND`].
const RENAME_ALL: [&str; 5] = [
    "ALTER TABLE u RENAME CONSTRAINT u_pkey TO n_pk",
    "ALTER TABLE u RENAME CONSTRAINT ua TO n_a",
    "ALTER TABLE u RENAME CONSTRAINT ub TO n_b",
    "ALTER TABLE u RENAME CONSTRAINT uc TO n_c",
    "ALTER TABLE u RENAME CONSTRAINT ud TO n_d",
];

/// Rows of [`EVERY_KIND`] that each violate one constraint once the row
/// `(1, 1, 1, 1, 1)` is there, in the order of [`RENAME_ALL`].
const VIOLATIONS: [&str; 5] = [
    "INSERT INTO u VALUES (1, 2, 1, 1, 2)",
    "INSERT INTO u VALUES (2, 1, 1, 1, 2)",
    "INSERT INTO u VALUES (2, 2, 0, 1, 2)",
    "INSERT INTO u VALUES (2, 2, 1, 7, 2)",
    "INSERT INTO u VALUES (2, 2, 1, 1, 1)",
];

/// `ok`, or the SQLSTATE that a statement fails with, for each of `statements`.
fn outcomes(cassie: &Cassie, session: &CassieSession, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| match cassie.execute_sql(session, sql, vec![]) {
            Ok(_) => OK.to_owned(),
            Err(error) => error.sql_state().to_owned(),
        })
        .collect()
}

fn run(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    outcomes(&fixture.cassie, &fixture.session, statements)
}

/// The first column of the rows that `sql` returns.
fn column(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<String> {
    let result = cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    result
        .rows()
        .iter()
        .map(|row| match &row[0] {
            Value::String(name) => name.to_string(),
            other => panic!("{sql}: {other:?} is not a name"),
        })
        .collect()
}

fn names(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    column(&fixture.cassie, &fixture.session, sql)
}

/// Whether each of `statements` fails with an error that quotes the name of
/// the same position in `violated`.
fn quote(cassie: &Cassie, session: &CassieSession, statements: &[&str], violated: &[&str]) -> bool {
    statements.iter().zip(violated).all(|(sql, name)| {
        cassie
            .execute_sql(session, sql, vec![])
            .is_err_and(|error| error.to_string().contains(&format!("'{name}'")))
    })
}

#[test]
fn should_name_an_added_constraint_as_postgresql_does() {
    for (setup, additions, expected) in [
        (
            vec![],
            vec![
                "ADD UNIQUE (a)",
                "ADD CHECK (b > 0)",
                "ADD FOREIGN KEY (b) REFERENCES p (id)",
            ],
            vec!["u_a_key", "u_b_check", "u_b_fkey", "u_pkey"],
        ),
        (
            vec![],
            vec!["ADD UNIQUE (a), ADD CHECK (b > 0), ADD FOREIGN KEY (b) REFERENCES p"],
            vec!["u_a_key", "u_b_check", "u_b_fkey", "u_pkey"],
        ),
        (
            vec![],
            vec![
                "ADD CHECK (b > 0)",
                "ADD CHECK (b > 1)",
                "ADD FOREIGN KEY (b) REFERENCES p (id)",
                "ADD FOREIGN KEY (b) REFERENCES p (id)",
                "ADD FOREIGN KEY (b) REFERENCES p",
            ],
            vec![
                "u_b_check",
                "u_b_check1",
                "u_b_fkey",
                "u_b_fkey1",
                "u_b_fkey2",
                "u_pkey",
            ],
        ),
        (
            vec![],
            vec!["ADD UNIQUE (a, b)", "ADD UNIQUE (\"C d\") INCLUDE (a, b)"],
            vec!["u_C d_a_b_key", "u_a_b_key", "u_pkey"],
        ),
        // Names that another index, table or constraint of the schema has.
        (
            vec![
                "CREATE TABLE w (id INT, a INT CONSTRAINT u_a_check CHECK (a > 0))",
                "CREATE INDEX u_a_key ON w (a)",
                "CREATE TABLE u_b_key (x INT)",
                "ALTER TABLE w ADD CONSTRAINT u_a_fkey FOREIGN KEY (a) REFERENCES p (id)",
            ],
            vec![
                "ADD UNIQUE (a)",
                "ADD UNIQUE (b)",
                "ADD CHECK (a > 0)",
                "ADD FOREIGN KEY (a) REFERENCES u (id)",
            ],
            vec![
                "u_a_check",
                "u_a_check1",
                "u_a_fkey",
                "u_a_fkey1",
                "u_a_key1",
                "u_b_key1",
                "u_pkey",
            ],
        ),
    ] {
        // Arrange
        let mut statements = vec![
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "CREATE TABLE u (id INT PRIMARY KEY, a INT, b INT, \"C d\" INT)",
        ];
        statements.extend(setup);
        let fixture = sql_fixture("constraint-names-added", &statements);

        // Act
        let added = additions
            .iter()
            .flat_map(|addition| run(&fixture, &[&format!("ALTER TABLE u {addition}")]))
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(added, vec![OK; additions.len()], "{additions:?}");
        assert_eq!(names(&fixture, NAMES), expected, "{additions:?}");
    }
}

#[test]
fn should_shorten_the_name_of_an_added_constraint() {
    // Arrange
    let table = "a_rather_long_table_name_with_many_characters";
    let field = "a_rather_long_column_name_too";
    let fixture = sql_fixture(
        "constraint-names-long",
        &[&format!("CREATE TABLE {table} ({field} INT)")],
    );

    // Act
    let added = [
        format!("ALTER TABLE {table} ADD UNIQUE ({field})"),
        format!("ALTER TABLE {table} ADD CHECK ({field} > 0)"),
        format!("ALTER TABLE {table} ADD CHECK ({field} > 1)"),
    ]
    .map(|sql| run(&fixture, &[&sql]));

    // Assert
    assert_eq!(added, [[OK]; 3]);
    assert_eq!(
        names(&fixture, NAMES),
        [
            "a_rather_long_table_name_wit_a_rather_long_column_name_t_check1",
            "a_rather_long_table_name_wit_a_rather_long_column_name_to_check",
            "a_rather_long_table_name_with_a_rather_long_column_name_too_key",
        ]
    );
}

#[test]
fn should_keep_the_name_of_an_added_constraint_when_its_table_is_renamed() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-table-rename",
        &[
            "CREATE TABLE u (id INT CONSTRAINT k PRIMARY KEY, a INT, b INT)",
            "INSERT INTO u VALUES (1, 1, 1)",
            "ALTER TABLE u ADD UNIQUE (a)",
            "ALTER TABLE u ADD CHECK (b > 0)",
            "ALTER TABLE u ADD FOREIGN KEY (b) REFERENCES u (id)",
        ],
    );

    // Act
    let outcomes = run(
        &fixture,
        &[
            "ALTER TABLE u RENAME TO moved",
            "ALTER TABLE moved RENAME COLUMN a TO z",
            "ALTER TABLE moved DROP CONSTRAINT u_a_key",
            "INSERT INTO moved VALUES (2, 1, 1)",
        ],
    );

    // Assert
    assert_eq!(outcomes, [OK; 4]);
    assert_eq!(names(&fixture, NAMES), ["k", "u_b_check", "u_b_fkey"]);
}

#[test]
fn should_enforce_a_constraint_that_was_added_without_a_name() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-enforced",
        &[
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "INSERT INTO p VALUES (5)",
            "CREATE TABLE u (id INT PRIMARY KEY, a INT, b INT, c INT, d INT, e INT)",
            "INSERT INTO u VALUES (1, 1, 5, 1, 1, NULL)",
        ],
    );

    // Act
    let added = run(
        &fixture,
        &[
            "ALTER TABLE u ADD UNIQUE (a)",
            "ALTER TABLE u ADD UNIQUE (c, d)",
            "ALTER TABLE u ADD UNIQUE NULLS NOT DISTINCT (e)",
            "ALTER TABLE u ADD CHECK (b > 1)",
            "ALTER TABLE u ADD FOREIGN KEY (b) REFERENCES p (id) ON DELETE CASCADE",
        ],
    );
    let written = run(
        &fixture,
        &[
            "INSERT INTO u VALUES (2, 1, 5, 2, 2, 2)",
            "INSERT INTO u VALUES (2, 2, 5, 1, 1, 2)",
            "INSERT INTO u VALUES (2, 2, 5, 2, 2, NULL)",
            "INSERT INTO u VALUES (2, 2, 0, 2, 2, 2)",
            "INSERT INTO u VALUES (2, 2, 7, 2, 2, 2)",
            "INSERT INTO u VALUES (2, 2, 5, 1, 2, 2)",
            "DELETE FROM p WHERE id = 5",
        ],
    );

    // Assert
    assert_eq!(added, [OK; 5]);
    assert_eq!(
        written,
        ["23505", "23505", "23505", "23514", "23503", OK, OK]
    );
    assert_eq!(names(&fixture, "SELECT a::text FROM u").len(), 0);
}

#[test]
fn should_refuse_an_unnamed_constraint_that_the_rows_violate() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-violated",
        &[
            "CREATE TABLE u (id INT PRIMARY KEY, a INT, b INT)",
            "INSERT INTO u VALUES (1, 1, 1), (2, 1, 1), (3, 5, 0)",
        ],
    );

    // Act
    let refused = run(
        &fixture,
        &[
            "ALTER TABLE u ADD UNIQUE (a)",
            "ALTER TABLE u ADD UNIQUE (a, b)",
            "ALTER TABLE u ADD CHECK (b > 0)",
            "ALTER TABLE u ADD FOREIGN KEY (a) REFERENCES u (id)",
        ],
    );

    // Assert
    assert_eq!(refused, ["23505", "23505", "23514", "23503"]);
    assert_eq!(names(&fixture, NAMES), ["u_pkey"]);
    assert_eq!(names(&fixture, INDEXES), ["u_pkey"]);
}

#[test]
fn should_rename_a_constraint_of_every_kind() {
    // Arrange
    let fixture = sql_fixture("constraint-names-renamed", &EVERY_KIND);
    let filled = run(
        &fixture,
        &[
            "INSERT INTO p VALUES (1)",
            "INSERT INTO u VALUES (1, 1, 1, 1, 1)",
        ],
    );

    // Act
    let renamed = run(&fixture, &RENAME_ALL);

    // Assert
    let new_names = ["n_pk", "n_a", "n_b", "n_c", "n_d"];
    assert_eq!(filled, [OK; 2]);
    assert_eq!(renamed, [OK; 5]);
    assert_eq!(names(&fixture, NAMES), ["n_a", "n_b", "n_c", "n_d", "n_pk"]);
    assert_eq!(names(&fixture, INDEXES), ["n_a", "n_d", "n_pk"]);
    assert!(quote(
        &fixture.cassie,
        &fixture.session,
        &VIOLATIONS,
        &new_names
    ));
    let arbiters = run(
        &fixture,
        &[
            "INSERT INTO u VALUES (1, 9, 9, 1, 9) ON CONFLICT ON CONSTRAINT n_pk DO NOTHING",
            "INSERT INTO u VALUES (9, 1, 9, 1, 9) ON CONFLICT ON CONSTRAINT n_a DO NOTHING",
            "DROP INDEX n_a",
        ],
    );
    assert_eq!(arbiters, [OK, OK, "2BP01"]);
}

#[test]
fn should_drop_a_renamed_constraint_together_with_its_index() {
    // Arrange
    let mut statements = EVERY_KIND.to_vec();
    statements.push("INSERT INTO p VALUES (1)");
    statements.push("INSERT INTO u VALUES (1, 1, 1, 1, 1)");
    let fixture = sql_fixture("constraint-names-dropped", &statements);
    let renamed = run(&fixture, &RENAME_ALL);

    // Act
    let dropped = run(
        &fixture,
        &[
            "ALTER TABLE u DROP CONSTRAINT n_pk",
            "ALTER TABLE u DROP CONSTRAINT n_a",
            "ALTER TABLE u DROP CONSTRAINT n_b",
            "ALTER TABLE u DROP CONSTRAINT n_c",
            "ALTER TABLE u DROP CONSTRAINT n_d",
            "INSERT INTO u VALUES (1, 1, 1, 7, 1)",
            "INSERT INTO u VALUES (1, 1, 0, 7, 1)",
        ],
    );

    // Assert
    assert_eq!(renamed, [OK; 5]);
    assert_eq!(dropped, [OK; 7]);
    assert_eq!(names(&fixture, NAMES), Vec::<String>::new());
    assert_eq!(names(&fixture, INDEXES), Vec::<String>::new());
}

#[test]
fn should_refuse_to_drop_the_renamed_index_of_a_constraint() {
    // Arrange
    let fixture = sql_fixture("constraint-names-index-drop", &EVERY_KIND);

    // Act
    let outcomes = run(
        &fixture,
        &[
            "ALTER INDEX u_pkey RENAME TO n_pk",
            "ALTER INDEX ud RENAME TO n_d",
            "ALTER TABLE u RENAME CONSTRAINT ua TO n_a",
            "DROP INDEX n_pk",
            "DROP INDEX n_d",
            "DROP INDEX n_a",
        ],
    );

    // Assert
    assert_eq!(outcomes, [OK, OK, OK, "2BP01", "2BP01", "2BP01"]);
    assert_eq!(names(&fixture, INDEXES), ["n_a", "n_d", "n_pk"]);
}

#[test]
fn should_refuse_a_constraint_rename_that_postgresql_refuses() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-refused",
        &[
            "CREATE TABLE u (id INT PRIMARY KEY, a INT CONSTRAINT ua UNIQUE, b INT CONSTRAINT ub CHECK (b > 0))",
            "CREATE TABLE taken (x INT)",
            "CREATE INDEX plain ON u (b)",
        ],
    );

    for (rename, state) in [
        ("u RENAME CONSTRAINT nope TO x", "42704"),
        ("u RENAME CONSTRAINT plain TO x", "42704"),
        ("u RENAME CONSTRAINT ub TO ua", "42710"),
        ("u RENAME CONSTRAINT ub TO u_pkey", "42710"),
        ("u RENAME CONSTRAINT ub TO ub", "42710"),
        ("u RENAME CONSTRAINT ua TO ub", "42710"),
        ("u RENAME CONSTRAINT ua TO u_pkey", "42P07"),
        ("u RENAME CONSTRAINT ua TO taken", "42P07"),
        ("u RENAME CONSTRAINT ua TO plain", "42P07"),
        ("u RENAME CONSTRAINT ua", "42601"),
        ("u RENAME CONSTRAINT ua TO b c", "42601"),
        ("u RENAME CONSTRAINT ua TO b.c", "42601"),
        ("u RENAME CONSTRAINT ua TO b, ADD COLUMN c INT", "42601"),
        ("u ADD COLUMN c INT, RENAME CONSTRAINT ua TO b", "42601"),
        ("nowhere RENAME CONSTRAINT ua TO b", "42P01"),
        // Controls: no index carries the name of a CHECK.
        ("IF EXISTS nowhere RENAME CONSTRAINT ua TO b", OK),
        ("u RENAME CONSTRAINT ub TO taken", OK),
        ("u RENAME CONSTRAINT taken TO plain", OK),
        ("u RENAME CONSTRAINT plain TO ub", OK),
    ] {
        // Act
        let outcome = run(&fixture, &[&format!("ALTER TABLE {rename}")]);

        // Assert
        assert_eq!(outcome, [state], "{rename}");
    }
    assert_eq!(names(&fixture, NAMES), ["u_pkey", "ua", "ub"]);
    assert_eq!(names(&fixture, INDEXES), ["plain", "u_pkey", "ua"]);
}

#[test]
fn should_follow_the_transaction_with_a_renamed_constraint() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-transaction",
        &["CREATE TABLE u (id INT PRIMARY KEY, a INT CONSTRAINT ua UNIQUE, b INT CONSTRAINT ub CHECK (b > 0))"],
    );

    // Act
    let staged = run(
        &fixture,
        &[
            "BEGIN",
            "INSERT INTO u VALUES (1, 1, 1)",
            "ALTER TABLE u RENAME CONSTRAINT ua TO n_a",
            "SAVEPOINT s",
            "ALTER TABLE u RENAME CONSTRAINT n_a TO n_x",
            "ALTER TABLE u RENAME CONSTRAINT ub TO n_b",
        ],
    );
    let inside = names(&fixture, NAMES);
    let committed = run(
        &fixture,
        &["ROLLBACK TO s", "INSERT INTO u VALUES (2, 2, 1)", "COMMIT"],
    );
    let after_commit = (names(&fixture, NAMES), names(&fixture, INDEXES));
    let rolled_back = run(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE u RENAME CONSTRAINT n_a TO n_x",
            "ALTER TABLE u RENAME CONSTRAINT ub TO n_b",
            "ROLLBACK",
            "INSERT INTO u VALUES (3, 2, 1)",
        ],
    );

    // Assert
    assert_eq!(staged, [OK; 6]);
    assert_eq!(inside, ["n_b", "n_x", "u_pkey"]);
    assert_eq!(committed, [OK; 3]);
    assert_eq!(after_commit.0, ["n_a", "u_pkey", "ub"]);
    assert_eq!(after_commit.1, ["n_a", "u_pkey"]);
    assert_eq!(rolled_back, [OK, OK, OK, OK, "23505"]);
    assert_eq!(names(&fixture, NAMES), after_commit.0);
    assert_eq!(names(&fixture, INDEXES), after_commit.1);
}

#[test]
fn should_rename_a_constraint_that_the_same_transaction_added() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-added-in-transaction",
        &[
            "CREATE TABLE u (id INT PRIMARY KEY, a INT CONSTRAINT ua UNIQUE, b INT)",
            "INSERT INTO u VALUES (1, 1, 1)",
        ],
    );

    // Act
    let outcomes = run(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE u ADD CHECK (a > 0)",
            "ALTER TABLE u ADD UNIQUE (b, id)",
            "ALTER TABLE u RENAME CONSTRAINT u_a_check TO positive",
            "ALTER TABLE u RENAME CONSTRAINT u_b_id_key TO together",
            "ALTER TABLE u RENAME CONSTRAINT ua TO n_a",
            "ALTER TABLE u DROP CONSTRAINT n_a",
            "COMMIT",
            "INSERT INTO u VALUES (2, 0, 1)",
            "INSERT INTO u VALUES (2, 1, 1)",
        ],
    );

    // Assert
    assert_eq!(outcomes[..8], [OK; 8]);
    assert_eq!(outcomes[8..], ["23514", OK]);
    assert_eq!(
        names(
            &fixture,
            "SELECT conname FROM pg_constraint WHERE contype IN ('c', 'u') ORDER BY conname"
        ),
        ["positive", "together"]
    );
    assert_eq!(names(&fixture, INDEXES), ["together", "u_pkey"]);
}

#[test]
fn should_commit_the_rows_of_another_session_after_a_constraint_rename() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-two-sessions",
        &["CREATE TABLE u (id INT PRIMARY KEY, a INT CONSTRAINT ua UNIQUE, b INT CONSTRAINT ub CHECK (b > 0))"],
    );
    let other = fixture.cassie.create_session("other", None);
    let opened = outcomes(
        &fixture.cassie,
        &other,
        &["BEGIN", "INSERT INTO u VALUES (1, 1, 1)"],
    );

    // Act
    let renamed = run(
        &fixture,
        &[
            "ALTER TABLE u RENAME CONSTRAINT ua TO n_a",
            "ALTER TABLE u RENAME CONSTRAINT ub TO n_b",
        ],
    );
    let committed = outcomes(
        &fixture.cassie,
        &other,
        &["INSERT INTO u VALUES (2, 2, 2)", "COMMIT"],
    );

    // Assert
    assert_eq!((opened, renamed, committed), three_times_two_ok());
    assert!(quote(
        &fixture.cassie,
        &fixture.session,
        &[
            "INSERT INTO u VALUES (3, 2, 1)",
            "INSERT INTO u VALUES (3, 3, 0)"
        ],
        &["n_a", "n_b"],
    ));
}

fn three_times_two_ok() -> (Vec<String>, Vec<String>, Vec<String>) {
    let two = vec![OK.to_owned(); 2];
    (two.clone(), two.clone(), two)
}

#[test]
fn should_keep_a_constraint_rename_after_a_restart() {
    // Arrange
    let directory =
        crate::support_catalog_directory::CatalogDirectory::new("constraint-names-restart");
    let open = || {
        let cassie =
            Cassie::new_with_data_dir_and_config(&directory.0, CassieRuntimeConfig::default())
                .expect("open local Cassie");
        cassie.startup().expect("start local Cassie");
        cassie
    };
    let changed = {
        let cassie = open();
        let session = cassie.create_session("tester", None);
        let mut statements = EVERY_KIND.to_vec();
        statements.extend([
            "INSERT INTO p VALUES (1)",
            "INSERT INTO u VALUES (1, 1, 1, 1, 1)",
            "ALTER TABLE u ADD CHECK (d > 0)",
        ]);
        statements.extend(RENAME_ALL);
        outcomes(&cassie, &session, &statements)
    };

    // Act
    let cassie = open();
    let session = cassie.create_session("tester", None);

    // Assert
    assert_eq!(changed, [OK; 10]);
    assert_eq!(
        column(&cassie, &session, NAMES),
        ["n_a", "n_b", "n_c", "n_d", "n_pk", "u_d_check"]
    );
    assert_eq!(column(&cassie, &session, INDEXES), ["n_a", "n_d", "n_pk"]);
    assert!(quote(
        &cassie,
        &session,
        &VIOLATIONS,
        &["n_pk", "n_a", "n_b", "n_c", "n_d"]
    ));
    assert_eq!(
        outcomes(
            &cassie,
            &session,
            &[
                "ALTER TABLE u DROP CONSTRAINT n_a",
                "INSERT INTO u VALUES (2, 1, 1, 1, 2)",
            ]
        ),
        [OK; 2]
    );
}

/// `pg_constraint` lists an unnamed primary key as `<table>_pkey`.
#[test]
fn should_find_an_unnamed_primary_key_by_its_listed_name() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-primary-key",
        &[
            "CREATE TABLE u (id INT PRIMARY KEY, a INT NOT NULL UNIQUE)",
            "CREATE TABLE w (id INT PRIMARY KEY, a INT REFERENCES w (id))",
            "CREATE TABLE x (id INT PRIMARY KEY)",
        ],
    );

    // Act
    let index_renamed = run(&fixture, &["ALTER INDEX x_pkey RENAME TO x_key"]);
    let after_index = names(
        &fixture,
        "SELECT conname FROM pg_constraint WHERE conname LIKE 'x%' AND contype = 'p'",
    );
    let outcomes = run(
        &fixture,
        &[
            "ALTER TABLE x DROP CONSTRAINT x_key",
            "INSERT INTO x VALUES (1), (1)",
            "ALTER TABLE w DROP CONSTRAINT w_pkey",
            "ALTER TABLE u DROP CONSTRAINT u_pkey",
            "INSERT INTO u VALUES (1, 1), (1, 2)",
            "INSERT INTO u VALUES (1, NULL)",
            "INSERT INTO u VALUES (1, 2)",
        ],
    );

    // Assert
    assert_eq!(index_renamed, [OK]);
    assert_eq!(after_index, ["x_key"]);
    assert_eq!(outcomes, [OK, OK, "2BP01", OK, OK, "23502", "23505"]);
}

#[test]
fn should_treat_a_not_null_constraint_as_a_named_one() {
    // Arrange
    let fixture = sql_fixture(
        "constraint-names-not-null",
        &["CREATE TABLE u (id INT PRIMARY KEY, v INT NOT NULL, w INT UNIQUE)"],
    );

    // Act
    let outcomes = run(
        &fixture,
        &[
            "ALTER TABLE u RENAME CONSTRAINT u_v_not_null TO u_v_needed",
            "ALTER TABLE u RENAME CONSTRAINT u_v_needed TO u_w_key",
            "ALTER TABLE u DROP CONSTRAINT u_v_not_null",
            "ALTER TABLE u DROP CONSTRAINT u_id_not_null",
            "INSERT INTO u VALUES (1, NULL, 1)",
        ],
    );
    let kept = names(
        &fixture,
        "SELECT conname FROM pg_constraint WHERE contype = 'n' ORDER BY conname",
    );
    let dropped = run(
        &fixture,
        &[
            "ALTER TABLE u DROP CONSTRAINT u_v_needed",
            "INSERT INTO u VALUES (1, NULL, 1)",
            "INSERT INTO u VALUES (NULL, 1, 2)",
        ],
    );

    // Assert
    assert_eq!(outcomes, [OK, "42710", "42704", "42P16", "23502"]);
    assert_eq!(kept, ["u_id_not_null", "u_v_needed"]);
    assert_eq!(dropped, [OK, OK, "23502"]);
}
