//! A generated comparison of literals without a type in every place that gives
//! them one, for 20 column types, with the answers of `PostgreSQL` 19.

use crate::support_sql_script::{sql, Database};

/// One statement, the answer of `PostgreSQL` and, for a documented limit, the
/// different answer of Cassie. An error is written as `!` and its SQLSTATE,
/// `|` separates the rows, and `''` is a single empty row.
const PLACES: &str = include_str!("../../../fixtures/types/untyped_literals.tsv");

const TABLE: [&str; 2] = [
    "CREATE TABLE q (id INT PRIMARY KEY, s SMALLINT, i INT, l BIGINT, n NUMERIC(8,2), r REAL, \
     f DOUBLE PRECISION, t TEXT, vc VARCHAR(5), c CHAR(4), b BOOLEAN, d DATE, tm TIME, \
     ts TIMESTAMP, tz TIMESTAMPTZ, iv INTERVAL, u UUID, bin BYTEA, j JSONB, ia INT[], ta TEXT[])",
    r#"INSERT INTO q VALUES (1, '7', '7', '7', '7.5', '1.5', '1.5', 'abc', 'abc', 'ab', 't',
       '2024-01-10', '10:00', '2024-01-10 10:00', '2024-01-10 10:00+00', '2 days',
       '00000000-0000-0000-0000-000000000001', '\x0102', '{"a":1}', '{1,2,3}', '{a,b}')"#,
];

/// Refs #2604.
#[test]
fn should_read_an_untyped_literal_as_postgresql_does_in_every_place() {
    // Arrange
    let mut database = Database::with(&TABLE);
    let mut script = Vec::new();
    for line in PLACES.lines() {
        let mut fields = line.split('\t');
        let statement = fields.next().expect("a statement");
        let answer = fields.next_back().expect("an answer");
        let is_write = statement.starts_with("UPDATE");
        if is_write {
            script.push(sql("BEGIN").completes("BEGIN"));
        }
        script.push(match answer.strip_prefix('!') {
            Some(sqlstate) => sql(statement).fails(sqlstate),
            None if answer.is_empty() => sql(statement).returns_nothing(),
            None if answer == "''" => sql(statement).returns(&[""]),
            None => sql(statement).returns(&answer.split('|').collect::<Vec<_>>()),
        });
        if is_write {
            script.push(sql("ROLLBACK").completes("ROLLBACK"));
        }
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
