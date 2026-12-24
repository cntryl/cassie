//! Column alias lists over whole rows, over views and inside `LATERAL`. The
//! expected rows are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const REPEAT_SETUP: &[&str] = &[
    "CREATE TABLE ja (k INT, u INT)",
    "INSERT INTO ja VALUES (1, 10)",
    "CREATE TABLE jb (k INT, c INT)",
    "INSERT INTO jb VALUES (1, 100)",
    "CREATE TABLE jt (k INT, u INT, w TEXT)",
    "INSERT INTO jt VALUES (1, 10, 'one'), (2, 20, 'two')",
    "CREATE TABLE jm (k INT, w TEXT)",
    "INSERT INTO jm VALUES (1, 'one')",
];

const VIEW_SETUP: &[&str] = &[
    "CREATE TABLE lt (k INT, u INT, w TEXT)",
    "INSERT INTO lt VALUES (1, 10, 'a'), (2, 20, 'b')",
    "CREATE TABLE lo (id INT, name TEXT)",
    "INSERT INTO lo VALUES (1, 'one'), (2, 'two')",
    "CREATE VIEW lv AS SELECT * FROM lt",
    "CREATE MATERIALIZED VIEW lm AS SELECT * FROM lt",
];

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn names(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    let result = fixture.execute(sql).expect(sql);
    result
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect()
}

#[test]
fn should_name_a_whole_row_by_the_list_beside_repeated_unlisted_names() {
    // Arrange
    let fixture = sql_fixture("list-whole-row-repeated", REPEAT_SETUP);
    let source = "(SELECT ja.k, ja.u, jb.k, ja.u FROM ja JOIN jb ON jb.k = ja.k) x(a)";

    // Act
    let listed = names(&fixture, &format!("SELECT * FROM {source}"));
    let rows = fixture.rows(&format!(
        "SELECT row_to_json(x)::text, x::text, to_jsonb(x)::text FROM {source}"
    ));

    // Assert
    assert_eq!(listed, ["a", "u", "k", "u"]);
    assert_eq!(
        rows,
        vec![vec![
            text(r#"{"a":1,"u":10,"k":1,"u":10}"#),
            text("(1,10,1,10)"),
            text(r#"{"a": 1, "k": 1, "u": 10}"#),
        ]]
    );
}

#[test]
fn should_name_a_joined_whole_row_by_the_list_beside_repeated_unlisted_names() {
    // Arrange
    let fixture = sql_fixture("list-whole-row-joined", REPEAT_SETUP);
    let source = "(SELECT * FROM jt LEFT JOIN jm ON jm.k = jt.k) x(a)";

    // Act
    let listed = names(&fixture, &format!("SELECT * FROM {source}"));
    let rows = fixture.rows(&format!(
        "SELECT x.a, row_to_json(x)::text, x::text, to_jsonb(x)::text FROM {source} \
         ORDER BY x.a"
    ));

    // Assert
    assert_eq!(listed, ["a", "u", "w", "k", "w"]);
    assert_eq!(
        rows,
        vec![
            vec![
                Value::Int64(1),
                text(r#"{"a":1,"u":10,"w":"one","k":1,"w":"one"}"#),
                text("(1,10,one,1,one)"),
                text(r#"{"a": 1, "k": 1, "u": 10, "w": "one"}"#),
            ],
            vec![
                Value::Int64(2),
                text(r#"{"a":2,"u":20,"w":"two","k":null,"w":null}"#),
                text("(2,20,two,,)"),
                text(r#"{"a": 2, "k": null, "u": 20, "w": null}"#),
            ],
        ]
    );
}

#[test]
fn should_give_listed_names_past_the_identity_that_a_view_passes_on() {
    // Arrange
    let fixture = sql_fixture("list-over-views", VIEW_SETUP);
    let statements = [
        "SELECT * FROM lv y(a) ORDER BY a",
        "SELECT * FROM (SELECT * FROM lv) y(a) ORDER BY a",
        "WITH q(a) AS (SELECT * FROM lv) SELECT * FROM q ORDER BY a",
        "SELECT * FROM lm y(a) ORDER BY a",
    ];

    // Act
    let listed = names(&fixture, statements[0]);
    let rows = statements.map(|sql| (sql, fixture.rows(sql)));
    let filtered = fixture.rows("SELECT y.a, y.u FROM lv y(a) WHERE y.a = 2");

    // Assert
    let both = vec![
        vec![Value::Int64(1), Value::Int64(10), text("a")],
        vec![Value::Int64(2), Value::Int64(20), text("b")],
    ];
    assert_eq!(listed, ["a", "u", "w"]);
    assert_eq!(rows, statements.map(|sql| (sql, both.clone())));
    assert_eq!(filtered, vec![vec![Value::Int64(2), Value::Int64(20)]]);
}

#[test]
fn should_give_listed_names_past_the_identity_that_a_qualified_star_passes_on() {
    // Arrange
    let fixture = sql_fixture("list-over-qualified-star", VIEW_SETUP);

    // Act
    let rows = fixture.rows("SELECT a FROM (SELECT i.* FROM lt i) y(a) ORDER BY a");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
}

#[test]
fn should_refuse_more_names_than_a_view_declares() {
    // Arrange
    let fixture = sql_fixture("list-over-view-too-long", VIEW_SETUP);

    // Act
    let state = fixture
        .error("SELECT * FROM lv y(a, b, c, d)")
        .descriptor()
        .sql_state;

    // Assert
    assert_eq!(state, "42P10");
}

#[test]
fn should_compare_a_listed_column_with_an_outer_one_inside_lateral() {
    // Arrange
    let fixture = sql_fixture("list-inside-lateral", VIEW_SETUP);
    let statements = [
        "SELECT o.name, x.a FROM lo o, \
         LATERAL (SELECT * FROM (SELECT i.* FROM lt i) y(a) WHERE y.a = o.id) x \
         ORDER BY o.name",
        "SELECT o.name, x.a FROM lo o, \
         LATERAL (SELECT * FROM lv y(a) WHERE y.a = o.id) x ORDER BY o.name",
    ];

    // Act
    let rows = statements.map(|sql| (sql, fixture.rows(sql)));

    // Assert
    let both = vec![
        vec![text("one"), Value::Int64(1)],
        vec![text("two"), Value::Int64(2)],
    ];
    assert_eq!(rows, statements.map(|sql| (sql, both.clone())));
}
