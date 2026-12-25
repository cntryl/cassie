//! `DROP COLUMN` of a column that an index covers or that an index of the same
//! transaction used (#2328). Expected results are PostgreSQL 18.6's.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const OK: &str = "ok";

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

fn int(value: i64) -> Value {
    Value::Int64(value)
}

/// Whether a column of `table` still has a UNIQUE rule.
fn has_unique_rule(fixture: &SqlFixture, table: &str) -> bool {
    fixture
        .cassie
        .catalog
        .get_constraints(table)
        .iter()
        .any(|constraint| constraint.unique && !constraint.primary_key)
}

#[test]
fn should_commit_the_drop_of_an_index_before_its_column() {
    for [first, second] in [
        ["DROP INDEX v_i", "ALTER TABLE v DROP COLUMN b"],
        ["DROP INDEX v_i", "ALTER TABLE v DROP COLUMN a"],
        [
            "ALTER TABLE v DROP CONSTRAINT v_u",
            "ALTER TABLE v DROP COLUMN b",
        ],
        [
            "ALTER TABLE v DROP CONSTRAINT v_u",
            "ALTER TABLE v DROP COLUMN a",
        ],
        // Control: passes without the fix.
        ["ALTER TABLE v DROP COLUMN b", "DROP INDEX IF EXISTS v_i"],
    ] {
        // Arrange
        let fixture = sql_fixture(
            "covered-index-then-column",
            &[
                "CREATE TABLE v (a INT, b INT, c INT)",
                "CREATE INDEX v_i ON v (a) INCLUDE (b)",
                "ALTER TABLE v ADD CONSTRAINT v_u UNIQUE (a) INCLUDE (b)",
                "INSERT INTO v VALUES (1, 1, 1)",
            ],
        );

        // Act
        let dropped = run(&fixture, &["BEGIN", first, second, "COMMIT"]);

        // Assert
        assert_eq!(dropped, [OK; 4], "{first}; {second}");
        assert_eq!(
            run(
                &fixture,
                &["CREATE INDEX v_i ON v (c)", "INSERT INTO v (c) VALUES (2)"]
            ),
            [OK, OK],
            "{first}; {second}"
        );
        assert_eq!(
            fixture.rows("SELECT c FROM v ORDER BY c"),
            vec![vec![int(1)], vec![int(2)]],
            "{first}; {second}"
        );
    }
}

#[test]
fn should_commit_the_drop_of_an_index_before_its_table() {
    for drop in ["DROP INDEX v_i", "ALTER TABLE v DROP CONSTRAINT v_u"] {
        // Arrange
        let fixture = sql_fixture(
            "covered-index-then-table",
            &[
                "CREATE TABLE v (a INT, CONSTRAINT v_u UNIQUE (a))",
                "CREATE INDEX v_i ON v (a)",
                "INSERT INTO v VALUES (1)",
            ],
        );

        // Act
        let dropped = run(&fixture, &["BEGIN", drop, "DROP TABLE v", "COMMIT"]);

        // Assert
        assert_eq!(dropped, [OK; 4], "{drop}");
        assert_eq!(
            run(
                &fixture,
                &[
                    "CREATE TABLE v (a INT, CONSTRAINT v_u UNIQUE (a))",
                    "CREATE INDEX v_i ON v (a)",
                    "INSERT INTO v VALUES (1)",
                    "INSERT INTO v VALUES (1)",
                ]
            ),
            [OK, OK, OK, "23505"],
            "{drop}"
        );
    }
}

#[test]
fn should_commit_the_drop_of_an_index_that_only_the_transaction_knew() {
    for statements in [
        &[
            "BEGIN",
            "CREATE INDEX n_i ON n (a) INCLUDE (b)",
            "DROP INDEX n_i",
            "ALTER TABLE n DROP COLUMN b",
            "COMMIT",
        ][..],
        &[
            "BEGIN",
            "DROP INDEX n_old",
            "ALTER TABLE n RENAME TO n2",
            "ALTER TABLE n2 DROP COLUMN b",
            "ALTER TABLE n2 RENAME TO n",
            "COMMIT",
        ],
    ] {
        // Arrange
        let fixture = sql_fixture(
            "covered-index-of-the-transaction",
            &[
                "CREATE TABLE n (a INT, b INT)",
                "CREATE INDEX n_old ON n (a) INCLUDE (b)",
                "INSERT INTO n VALUES (1, 1)",
            ],
        );

        // Act
        let dropped = run(&fixture, statements);

        // Assert
        assert_eq!(dropped, vec![OK; statements.len()], "{statements:?}");
        assert_eq!(
            run(
                &fixture,
                &["CREATE INDEX n_i ON n (a)", "INSERT INTO n VALUES (1)"]
            ),
            [OK, OK],
            "{statements:?}"
        );
        assert_eq!(
            fixture.rows("SELECT a FROM n WHERE a = 1"),
            vec![vec![int(1)], vec![int(1)]],
            "{statements:?}"
        );
    }
}

#[test]
fn should_drop_a_unique_constraint_with_the_column_it_covers() {
    for setup in [
        &["CREATE TABLE u (x INT, y INT, z INT, UNIQUE (x) INCLUDE (y))"][..],
        &["CREATE TABLE u (x INT NOT NULL DEFAULT 4, y INT, z INT, CONSTRAINT u_k UNIQUE (x) INCLUDE (y))"],
        &["CREATE TABLE u (x INT, y INT, z INT, UNIQUE NULLS NOT DISTINCT (x) INCLUDE (z, y))"],
        &["CREATE TABLE u (x INT, y INT, z INT, PRIMARY KEY (x, z), UNIQUE (x) INCLUDE (y))"],
        &[
            "CREATE TABLE u (x INT, w INT, z INT)",
            "ALTER TABLE u ADD CONSTRAINT u_k UNIQUE (x) INCLUDE (w)",
            "ALTER TABLE u RENAME COLUMN w TO y",
        ],
        &[
            "CREATE TABLE u (x INT, y INT, z INT)",
            "CREATE UNIQUE INDEX u_i ON u (x) INCLUDE (y)",
            "ALTER TABLE u ADD CONSTRAINT u_k UNIQUE USING INDEX u_i",
        ],
        &[
            "CREATE TABLE old (x INT, w INT, z INT, UNIQUE (x) INCLUDE (w))",
            "ALTER TABLE old RENAME TO u",
            "ALTER TABLE u RENAME COLUMN w TO y",
        ],
    ] {
        // Arrange
        let fixture = sql_fixture("covered-constraint", setup);

        // Act
        let changed = run(
            &fixture,
            &[
                "INSERT INTO u (x, y, z) VALUES (1, 1, 1)",
                "INSERT INTO u (x, y, z) VALUES (1, 2, 2)",
                "ALTER TABLE u DROP COLUMN y",
                "INSERT INTO u (x, z) VALUES (1, 2)",
                "INSERT INTO u (x, z) VALUES (1, 3) ON CONFLICT (x) DO NOTHING",
            ],
        );

        // Assert
        assert_eq!(changed, [OK, "23505", OK, OK, "42P10"], "{setup:?}");
        assert!(!has_unique_rule(&fixture, "u"), "{setup:?}");
    }
}

#[test]
fn should_drop_a_composite_constraint_with_the_column_it_covers() {
    // Arrange
    let fixture = sql_fixture(
        "covered-composite-constraint",
        &[
            "CREATE TABLE p (a INT, b INT, c INT, d INT, CONSTRAINT p_u UNIQUE (a, b) INCLUDE (c, d))",
            "INSERT INTO p VALUES (1, 1, 1, 1)",
        ],
    );

    // Act
    let dropped = run(&fixture, &["ALTER TABLE p DROP COLUMN d, DROP COLUMN c"]);
    let left = has_unique_rule(&fixture, "p");
    let changed = run(
        &fixture,
        &[
            "INSERT INTO p VALUES (1, 1)",
            "ALTER TABLE p ADD CONSTRAINT p_u UNIQUE (a, b)",
            "DELETE FROM p",
            "ALTER TABLE p ADD CONSTRAINT p_u UNIQUE (a, b)",
            "INSERT INTO p VALUES (1, 1)",
            "INSERT INTO p VALUES (1, 1)",
        ],
    );

    // Assert
    assert_eq!(dropped, [OK]);
    assert!(!left, "the constraint goes with its covered column");
    assert_eq!(changed, [OK, "23505", OK, OK, OK, "23505"]);
}

// Control: passes without the fix.
#[test]
fn should_keep_the_other_rules_of_a_table_that_loses_a_column() {
    // Arrange
    let fixture = sql_fixture(
        "covered-other-rules",
        &[
            "CREATE TABLE k (x INT NOT NULL CHECK (x > 0), y INT, z INT UNIQUE, w INT, CONSTRAINT k_u UNIQUE (x) INCLUDE (w))",
            "CREATE UNIQUE INDEX k_i ON k (w) INCLUDE (y)",
            "INSERT INTO k VALUES (1, 1, 1, 1)",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "ALTER TABLE k DROP COLUMN y",
            "INSERT INTO k VALUES (1, 2, 2)",
            "INSERT INTO k VALUES (2, 1, 2)",
            "INSERT INTO k VALUES (NULL, 2, 2)",
            "INSERT INTO k VALUES (0, 2, 2)",
            "INSERT INTO k VALUES (2, 2, 1)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, "23505", "23505", "23502", "23514", OK]);
}

#[test]
fn should_keep_a_constraint_whose_covered_column_comes_back() {
    // Arrange
    let fixture = sql_fixture(
        "covered-rolled-back",
        &[
            "CREATE TABLE r (x INT, y INT, UNIQUE (x) INCLUDE (y))",
            "INSERT INTO r VALUES (1, 1)",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE r DROP COLUMN y",
            "INSERT INTO r VALUES (1)",
            "ROLLBACK",
            "INSERT INTO r VALUES (1, 2)",
            "BEGIN",
            "SAVEPOINT s",
            "ALTER TABLE r DROP COLUMN y",
            "ROLLBACK TO SAVEPOINT s",
            "INSERT INTO r VALUES (2, 2)",
            "COMMIT",
            "INSERT INTO r VALUES (2, 3)",
        ],
    );

    // Assert
    assert_eq!(
        changed,
        [OK, OK, OK, OK, "23505", OK, OK, OK, OK, OK, OK, "23505"]
    );
    assert!(has_unique_rule(&fixture, "r"));
}

#[test]
fn should_refuse_to_drop_a_column_under_a_referenced_key() {
    for key in [
        "ALTER TABLE w ADD CONSTRAINT w_u UNIQUE (x) INCLUDE (y)",
        "CREATE UNIQUE INDEX w_u ON w (x) INCLUDE (y)",
    ] {
        // Arrange
        let fixture = sql_fixture(
            "covered-referenced-key",
            &[
                "CREATE TABLE w (x INT, y INT)",
                key,
                // A partial index is no key that a foreign key can use.
                "CREATE UNIQUE INDEX w_partial ON w (x) WHERE x > 5",
                "CREATE TABLE child (x INT, CONSTRAINT child_fk FOREIGN KEY (x) REFERENCES w (x))",
                "INSERT INTO w VALUES (1, 1)",
                "INSERT INTO child VALUES (1)",
            ],
        );

        // Act
        let changed = run(
            &fixture,
            &[
                "ALTER TABLE w DROP COLUMN y",
                "INSERT INTO w VALUES (1, 2)",
                "INSERT INTO child VALUES (9)",
                "ALTER TABLE w DROP COLUMN y CASCADE",
                "INSERT INTO w VALUES (1)",
                "INSERT INTO child VALUES (9)",
            ],
        );

        // Assert
        assert_eq!(changed, ["2BP01", "23505", "23503", OK, OK, OK], "{key}");
    }
}

#[test]
fn should_drop_a_covered_column_when_a_reference_has_another_key() {
    for key in ["PRIMARY KEY (x)", "CHECK (x > 0)"] {
        // Arrange
        let table = format!("CREATE TABLE w (x INT, y INT, {key})");
        let fixture = sql_fixture(
            "covered-another-key",
            &[
                &table,
                "CREATE UNIQUE INDEX w_other ON w (x)",
                "ALTER TABLE w ADD CONSTRAINT w_u UNIQUE (x) INCLUDE (y)",
                "CREATE TABLE child (x INT, CONSTRAINT child_fk FOREIGN KEY (x) REFERENCES w (x))",
                "INSERT INTO w VALUES (1, 1)",
            ],
        );

        // Act
        let changed = run(
            &fixture,
            &[
                "ALTER TABLE w DROP COLUMN y",
                "INSERT INTO w VALUES (1)",
                "INSERT INTO child VALUES (1)",
                "INSERT INTO child VALUES (9)",
            ],
        );

        // Assert
        assert_eq!(changed, [OK, "23505", OK, "23503"], "{key}");
        assert!(!has_unique_rule(&fixture, "w"), "{key}");
    }
}

#[test]
fn should_drop_a_covered_column_that_references_its_own_table() {
    // Arrange
    let fixture = sql_fixture(
        "covered-self-reference",
        &[
            "CREATE TABLE s (x INT, y INT, CONSTRAINT s_u UNIQUE (x) INCLUDE (y))",
            "ALTER TABLE s ADD CONSTRAINT s_fk FOREIGN KEY (y) REFERENCES s (x)",
            "INSERT INTO s VALUES (1, 1)",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &["ALTER TABLE s DROP COLUMN y", "INSERT INTO s VALUES (1)"],
    );

    // Assert
    assert_eq!(changed, [OK, OK]);
}

#[test]
fn should_keep_a_covered_column_drop_after_a_restart() {
    // Arrange
    let directory = crate::support_catalog_directory::CatalogDirectory::new("covered-restart");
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
        outcomes(
            &cassie,
            &session,
            &[
                "CREATE TABLE l (x INT, y INT, z INT, UNIQUE (x) INCLUDE (y))",
                "CREATE INDEX l_i ON l (z)",
                "INSERT INTO l VALUES (1, 1, 1)",
                "BEGIN",
                "DROP INDEX l_i",
                "ALTER TABLE l DROP COLUMN z",
                "ALTER TABLE l DROP COLUMN y",
                "COMMIT",
            ],
        )
    };

    // Act
    let cassie = open();
    let session = cassie.create_session("tester", None);
    let after = outcomes(
        &cassie,
        &session,
        &[
            "INSERT INTO l VALUES (1)",
            "CREATE INDEX l_i ON l (x)",
            "INSERT INTO l VALUES (1)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK; 8]);
    assert_eq!(after, [OK; 3]);
}
