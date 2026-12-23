//! A whole row as JSON has the column names of its relation, whatever kind of
//! relation that is.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE buyers (id BIGINT PRIMARY KEY, name TEXT)",
            "CREATE TABLE sales (id BIGINT PRIMARY KEY, buyer BIGINT, total NUMERIC(10,2))",
            "CREATE TABLE notes (code TEXT, body TEXT)",
            "INSERT INTO buyers VALUES (1, 'Ann'), (2, NULL)",
            "INSERT INTO sales VALUES (1, 1, 10.5), (2, 1, 20)",
            "INSERT INTO notes VALUES ('x', 'y')",
        ],
    )
}

/// The first column as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| match &row[0] {
                Value::String(text) => text.clone(),
                Value::Null => "-".to_owned(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.to_string(),
    }
}

fn check<const N: usize>(fixture: &SqlFixture, cases: [(&str, &str); N]) {
    let answers = cases.map(|(sql, _)| answer(fixture, sql));
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_name_the_columns_of_a_derived_row() {
    // Arrange
    let fixture = fixture("whole-row-json-derived");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT row_to_json(t)::text FROM (SELECT id, name AS label FROM buyers ORDER BY id) t",
                r#"{"id":1,"label":"Ann"} {"id":2,"label":null}"#,
            ),
            (
                "SELECT to_jsonb(t)::text FROM (SELECT * FROM buyers WHERE id = 1) t",
                r#"{"id": 1, "name": "Ann"}"#,
            ),
            (
                "SELECT jsonb_agg(t ORDER BY t.id)::text FROM (SELECT id, name FROM buyers) t",
                r#"[{"id": 1, "name": "Ann"}, {"id": 2, "name": null}]"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT count(*), upper(max(name)) FROM buyers) t",
                r#"{"count":2,"upper":"ANN"}"#,
            ),
            (
                r#"SELECT row_to_json(t)::text FROM (SELECT id AS "buyerId", name AS "full name" FROM buyers WHERE id = 1) t"#,
                r#"{"buyerId":1,"full name":"Ann"}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT id FROM buyers UNION ALL SELECT 7 ORDER BY 1) t",
                r#"{"id":1} {"id":2} {"id":7}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT b.name, s.id AS sale FROM buyers b JOIN sales s ON s.buyer = b.id ORDER BY s.id) t",
                r#"{"name":"Ann","sale":1} {"name":"Ann","sale":2}"#,
            ),
            (
                "SELECT (t).label FROM (SELECT id, name AS label FROM buyers WHERE id = 1) t",
                "Ann",
            ),
            (
                "SELECT t::text FROM (SELECT id, name FROM buyers ORDER BY id) t",
                "(1,Ann) (2,)",
            ),
        ],
    );
}

#[test]
fn should_name_the_columns_of_other_kinds_of_relation() {
    // Arrange
    let fixture = fixture("whole-row-json-relations");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "WITH t AS (SELECT id, name FROM buyers) SELECT json_agg(t ORDER BY id)::text FROM t WHERE id = 1",
                r#"[{"id":1,"name":"Ann"}]"#,
            ),
            (
                "WITH t(a, b) AS (SELECT id, name FROM buyers) SELECT row_to_json(x)::text FROM t x WHERE a = 1",
                r#"{"a":1,"b":"Ann"}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (VALUES (1, 'a'), (2, 'b')) t(num, txt)",
                r#"{"num":1,"txt":"a"} {"num":2,"txt":"b"}"#,
            ),
            (
                "SELECT json_agg(s ORDER BY s.id)::text FROM buyers b JOIN sales s ON s.buyer = b.id GROUP BY b.id",
                "[{\"id\":1,\"buyer\":1,\"total\":10.50}, \n {\"id\":2,\"buyer\":1,\"total\":20.00}]",
            ),
            (
                "SELECT row_to_json(sales)::text FROM buyers JOIN sales ON sales.buyer = buyers.id WHERE sales.id = 1",
                r#"{"id":1,"buyer":1,"total":10.50}"#,
            ),
            (
                "SELECT to_jsonb(n)::text FROM buyers b CROSS JOIN notes n WHERE b.id = 1",
                r#"{"body": "y", "code": "x"}"#,
            ),
            (
                "SELECT row_to_json(s)::text FROM buyers b LEFT JOIN sales s ON s.buyer = b.id AND s.id = 1 ORDER BY b.id",
                r#"{"id":1,"buyer":1,"total":10.50} -"#,
            ),
        ],
    );
}

#[test]
fn should_name_the_columns_of_a_row_in_a_subquery() {
    // Arrange
    let fixture = fixture("whole-row-json-subquery");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT (SELECT json_agg(s ORDER BY s.id)::text FROM sales s WHERE s.buyer = b.id AND s.id < 2) FROM buyers b ORDER BY b.id",
                r#"[{"id":1,"buyer":1,"total":10.50}] -"#,
            ),
            (
                "SELECT (SELECT json_agg(sales)::text FROM sales WHERE sales.buyer = buyers.id AND sales.id = 2) FROM buyers ORDER BY buyers.id",
                r#"[{"id":2,"buyer":1,"total":20.00}] -"#,
            ),
            (
                "SELECT (SELECT row_to_json(t)::text FROM (SELECT x.id, x.name FROM buyers x WHERE x.id = 1) t) FROM buyers",
                r#"{"id":1,"name":"Ann"} {"id":1,"name":"Ann"}"#,
            ),
            (
                "SELECT jsonb_build_object('id', b.id, 'sales', (SELECT jsonb_agg(t ORDER BY t.id) FROM (SELECT id, total FROM sales) t))::text FROM buyers b WHERE b.id = 2",
                r#"{"id": 2, "sales": [{"id": 1, "total": 10.50}, {"id": 2, "total": 20.00}]}"#,
            ),
        ],
    );
}

#[test]
fn should_prefer_a_column_to_a_relation_of_the_same_name() {
    // Arrange
    let fixture = fixture("whole-row-json-column");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT name::text FROM buyers name WHERE name.id = 1",
                "Ann",
            ),
            (
                "WITH name AS (SELECT id, name FROM buyers) SELECT to_jsonb(name)::text FROM name WHERE id = 1",
                r#""Ann""#,
            ),
        ],
    );
}
