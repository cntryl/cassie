//! Undeclared parameters beside relations whose names differ only in case. Each
//! takes the type of its own relation, or stays untyped. The expected rows are
//! those of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: &[&str] = &[
    "CREATE TABLE tw (id INT PRIMARY KEY, v BIGINT)",
    "INSERT INTO tw VALUES (1, 7)",
    "CREATE TABLE \"TW\" (id TEXT PRIMARY KEY, v TEXT)",
    "INSERT INTO \"TW\" VALUES ('a', 'x')",
    "CREATE TABLE w (id TEXT PRIMARY KEY, v TEXT)",
    "INSERT INTO w VALUES ('w1', 'y')",
    "CREATE TABLE q (id TEXT PRIMARY KEY, v TEXT)",
    "INSERT INTO q VALUES ('1', 'one')",
    "CREATE TABLE \"Q\" (id INT PRIMARY KEY, v INT)",
    "INSERT INTO \"Q\" VALUES (1, 2)",
];

/// One statement, its parameters and its one value.
type Case = (&'static str, &'static [&'static str], &'static str);

fn run(cases: &'static [Case]) -> Vec<(&'static str, Rows)> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        for statement in SETUP {
            session.rows(statement).await;
        }
        let mut found = Vec::with_capacity(cases.len());
        for (sql, parameters, _) in cases {
            found.push((*sql, session.extended_rows(sql, parameters).await));
        }
        found
    })
}

fn expected(cases: &[Case]) -> Vec<(&'static str, Rows)> {
    cases
        .iter()
        .map(|(sql, _, value)| (*sql, vec![vec![Some((*value).to_owned())]]))
        .collect()
}

#[test]
fn should_type_a_parameter_by_its_own_table_beside_one_of_another_case() {
    // Arrange
    const CASES: &[Case] = &[
        ("SELECT tw.v FROM tw, \"TW\" WHERE tw.id = $1", &["1"], "7"),
        ("SELECT tw.v FROM \"TW\", tw WHERE tw.id = $1", &["1"], "7"),
        (
            "SELECT \"TW\".v FROM tw, \"TW\" WHERE \"TW\".id = $1",
            &["a"],
            "x",
        ),
        (
            "SELECT \"TW\".v FROM \"TW\", tw WHERE \"TW\".id = $1",
            &["a"],
            "x",
        ),
        (
            "SELECT \"TW\".v FROM tw, \"TW\" WHERE tw.v = $1 AND \"TW\".v = $2",
            &["7", "x"],
            "x",
        ),
        (
            "SELECT tw.v FROM tw JOIN w ON w.id = tw.v::text OR tw.v = 7 \
             JOIN \"TW\" ON \"TW\".id = $2 WHERE tw.id = $1",
            &["1", "a"],
            "7",
        ),
        ("SELECT q.id FROM q, \"Q\" WHERE q.id = $1", &["1"], "1"),
    ];

    // Act
    let actual = run(CASES);

    // Assert
    assert_eq!(actual, expected(CASES));
}

#[test]
fn should_type_a_parameter_by_its_own_relation_beside_an_alias_of_another_case() {
    // Arrange
    const CASES: &[Case] = &[
        (
            "WITH \"TW\" AS (SELECT id, v FROM w) \
             SELECT tw.v FROM tw, \"TW\" WHERE tw.id = $1",
            &["1"],
            "7",
        ),
        (
            "WITH \"TW\" AS (SELECT id, v FROM w) \
             SELECT \"TW\".v FROM tw, \"TW\" WHERE \"TW\".id = $1",
            &["w1"],
            "y",
        ),
        (
            "SELECT \"TW\".v FROM tw, (SELECT id, v FROM w) \"TW\" WHERE \"TW\".id = $1",
            &["w1"],
            "y",
        ),
        (
            "SELECT \"TW\".v FROM tw, w AS \"TW\" WHERE \"TW\".id = $1",
            &["w1"],
            "y",
        ),
        (
            "SELECT tw.v FROM tw, w AS \"TW\" WHERE tw.id = $1",
            &["1"],
            "7",
        ),
    ];

    // Act
    let actual = run(CASES);

    // Assert
    assert_eq!(actual, expected(CASES));
}
