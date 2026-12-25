//! A function, `VALUES` list or derived table that names a column `id` declares
//! it, also beside a hidden row identity. A column `"ID"` is another name.
//! Expected rows come from PostgreSQL 18.6.

use super::outer_id_references::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 10] = [
    "CREATE TABLE a (id INT PRIMARY KEY, k INT)",
    "CREATE TABLE n (k INT, r INT)",
    "CREATE TABLE n1 (k INT)",
    "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO n VALUES (1, 2), (2, 9), (3, 3)",
    "INSERT INTO n1 VALUES (7)",
    "CREATE TABLE m (t INT, k INT)",
    "INSERT INTO m VALUES (50, 1), (60, 3)",
    "CREATE TABLE l (t INT, u INT)",
    "INSERT INTO l VALUES (50, 8)",
];

const ROWS: &str = "SELECT id, k FROM a ORDER BY id";

fn fixture() -> SqlFixture {
    sql_fixture("declared-id-sources", &SETUP)
}

fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let fixture = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, answer(&fixture, sql)))
        .collect()
}

fn expected<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

/// The rows of `a` once each statement has run.
fn left<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(statement, _)| {
            let fixture = fixture();
            answer(&fixture, statement);
            (*statement, answer(&fixture, ROWS))
        })
        .collect()
}

#[test]
fn should_read_the_id_of_a_function_beside_a_hidden_identity() {
    // Arrange
    let cases = [
        ("SELECT k FROM a WHERE id IN (SELECT id FROM generate_series(2, 2) g(id), n1)", "20"),
        ("SELECT k FROM a WHERE id IN (SELECT id FROM (VALUES (2)) v(id), n1)", "20"),
        ("SELECT k FROM a WHERE k IN (SELECT id * 10 FROM generate_series(1, 2) AS id, n WHERE n.k = id) ORDER BY k", "10 20"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_delete_by_the_id_of_a_function_beside_a_hidden_identity() {
    // Arrange
    let cases = [
        ("DELETE FROM a WHERE k IN (SELECT id * 10 FROM generate_series(1, 2) AS id, n WHERE n.k = id)", "3|30"),
        ("DELETE FROM a WHERE k IN (SELECT id * 10 FROM n CROSS JOIN generate_series(1, 2) AS id)", "3|30"),
        ("DELETE FROM a WHERE EXISTS (SELECT 1 FROM n CROSS JOIN LATERAL generate_series(1, 2) AS id WHERE n.k = id AND id = a.id)", "3|30"),
    ];

    // Act
    let actual = left(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_listed_id_of_a_derived_table_that_lists_the_hidden_one() {
    // Arrange
    let cases = [
        ("SELECT k FROM a WHERE id IN (SELECT id FROM (SELECT n.*, 2 AS id FROM n) q)", "20"),
        ("SELECT k FROM a WHERE id IN (SELECT q.id FROM (SELECT n.*, k + 1 AS id FROM n) q) ORDER BY k", "20 30"),
        ("SELECT k FROM a WHERE id IN (SELECT id FROM (SELECT x.*, 2 AS id FROM n x) q)", "20"),
        ("SELECT k FROM a WHERE EXISTS (SELECT 1 FROM (SELECT n.*, 2 AS id FROM n) q WHERE a.id = id)", "20"),
        ("WITH q AS (SELECT n.*, 2 AS id FROM n) SELECT k FROM a WHERE id IN (SELECT id FROM q)", "20"),
        ("SELECT * FROM (SELECT n.*, 2 AS id FROM n) q ORDER BY k", "1|2|2 2|9|2 3|3|2"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_write_by_the_listed_id_of_a_derived_table_that_lists_the_hidden_one() {
    // Arrange
    let cases = [
        (
            "UPDATE a SET k = 0 WHERE id IN (SELECT id FROM (SELECT n.*, 2 AS id FROM n) AS q)",
            "1|10 2|0 3|30",
        ),
        (
            "UPDATE a SET k = (SELECT max(id) FROM (SELECT n.*, 7 AS id FROM n) q)",
            "1|7 2|7 3|7",
        ),
    ];

    // Act
    let actual = left(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_take_a_quoted_upper_case_column_for_another_name() {
    // Arrange
    let cases = [
        (
            "DELETE FROM a WHERE id IN (SELECT id FROM (SELECT 2 AS \"ID\") q)",
            "",
        ),
        (
            "DELETE FROM a WHERE EXISTS (SELECT 1 FROM (SELECT 2 AS \"ID\") q WHERE id = 2)",
            "1|10 3|30",
        ),
    ];

    // Act
    let actual = left(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_not_read_a_quoted_upper_case_column_as_an_unquoted_lower_case_name() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2245-quoted-column-case",
        &[
            "CREATE TABLE nn (k INT)",
            "INSERT INTO nn VALUES (1)",
            r#"CREATE TABLE u (k INT, "ID" INT)"#,
            r#"INSERT INTO u VALUES (1, 7)"#,
        ],
    );

    // Act
    let missing = fixture.error(r#"SELECT id FROM (SELECT *, 2 AS "ID" FROM nn) q"#);
    let whole_row = fixture.execute(r#"SELECT row_to_json(a) FROM u a"#);
    let view = fixture.execute(r#"CREATE MATERIALIZED VIEW m_2245 AS SELECT "ID", 1 AS id FROM u"#);
    let view_rows = view
        .as_ref()
        .map(|_| fixture.rows(r#"SELECT "ID", id FROM m_2245"#));

    // Assert
    assert_eq!(missing.sql_state(), "42703");
    let whole_row = whole_row.expect("row_to_json of a table with a quoted case twin");
    assert_eq!(whole_row.rows().len(), 1);
    view.expect("quoted case-twin and lower-case output names stay distinct");
    assert_eq!(
        view_rows.expect("materialized view result"),
        vec![vec![Value::Int64(7), Value::Int64(1)]]
    );
}

#[test]
fn should_read_the_listed_id_beside_every_column_of_a_join_with_using() {
    // Arrange
    let cases = [
        ("SELECT * FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) q ORDER BY k", "1|2|50|2 3|3|60|2"),
        ("SELECT * FROM (SELECT *, 2 AS id FROM n x LEFT JOIN m y USING (k)) q ORDER BY k", "1|2|50|2 2|9|-|2 3|3|60|2"),
        ("SELECT * FROM (SELECT x.*, 2 AS id FROM n x JOIN m y USING (k)) q ORDER BY k", "1|2|2 3|3|2"),
        ("SELECT * FROM (SELECT y.*, 2 AS id FROM n x JOIN m y USING (k)) q ORDER BY k", "50|1|2 60|3|2"),
        ("SELECT * FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k) JOIN l z USING (t)) q", "50|1|2|8|2"),
        ("SELECT * FROM (SELECT *, 2 AS id FROM m x JOIN m y USING (t, k)) q ORDER BY k", "50|1|2 60|3|2"),
        ("SELECT * FROM (SELECT *, 2 AS id FROM n JOIN m USING (k)) q ORDER BY k", "1|2|50|2 3|3|60|2"),
        ("SELECT id FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) q", "2 2"),
        ("SELECT k FROM a WHERE id IN (SELECT id FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) q)", "20"),
        ("WITH q AS (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) SELECT k FROM a WHERE id IN (SELECT id FROM q)", "20"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_delete_by_the_listed_id_of_a_join_with_using() {
    // Arrange
    let cases = [
        ("DELETE FROM a WHERE id IN (SELECT id FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) q)", "1|10 3|30"),
        ("DELETE FROM a WHERE id NOT IN (SELECT id FROM (SELECT *, 2 AS id FROM n x JOIN m y USING (k)) q)", "2|20"),
        ("UPDATE a SET k = 0 WHERE id IN (SELECT id FROM (SELECT *, 2 AS id FROM n x LEFT JOIN m y USING (k)) q)", "1|10 2|0 3|30"),
    ];

    // Act
    let actual = left(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}
