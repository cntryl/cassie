//! `*` gives the columns of a table in their order, also where the select list
//! names one of them before it (PostgreSQL 18.6).
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE d (id INT PRIMARY KEY, x TEXT, n INT)",
            "INSERT INTO d VALUES (7, 'q', 70)",
            "CREATE TABLE c (id INT PRIMARY KEY, x TEXT, n INT) USING columnar",
            "INSERT INTO c VALUES (7, 'q', 70)",
            "CREATE TABLE g (x TEXT, y INT)",
            "INSERT INTO g VALUES ('a', 1)",
            "CREATE VIEW v AS SELECT n AS k, * FROM d",
            "CREATE TABLE stored (k INT, id INT, x TEXT, n INT)",
        ],
    )
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

/// `first`, followed by the only row of `d` and `c`.
fn before_table_row(first: &[Value]) -> Vec<Value> {
    let row = [Value::Int64(7), text("q"), Value::Int64(70)];
    [first, &row].concat()
}

/// The statements whose only row is not `first` followed by the row of the table.
fn wrong_rows(fixture: &SqlFixture, statements: &[(&str, Vec<Value>)]) -> Vec<String> {
    let mut wrong = Vec::new();
    for (sql, first) in statements {
        let expected = before_table_row(first);
        let rows = fixture.rows(sql);
        if rows != [expected] {
            wrong.push(format!("{sql}: {rows:?}"));
        }
    }
    wrong
}

#[test]
fn should_give_a_star_the_columns_of_the_table_after_a_named_column() {
    // Arrange
    let fixture = fixture("star-after-column");
    let (n, x) = (Value::Int64(70), text("q"));
    let statements = [
        ("SELECT n, * FROM d", vec![n.clone()]),
        ("SELECT n AS id, * FROM d", vec![n.clone()]),
        ("SELECT x AS y, * FROM d", vec![x.clone()]),
        ("SELECT n, x, * FROM d", vec![n.clone(), x.clone()]),
        ("SELECT n, 1, * FROM d", vec![n.clone(), Value::Int64(1)]),
        ("SELECT n + 1, * FROM d", vec![Value::Int64(71)]),
        ("SELECT n, * FROM c", vec![n]),
        ("SELECT x, * FROM c", vec![x]),
    ];

    // Act
    let wrong = wrong_rows(&fixture, &statements);

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_give_a_star_the_columns_of_the_table_beside_a_filter_or_a_limit() {
    // Arrange
    let fixture = fixture("star-filter-limit");
    let n = Value::Int64(70);
    let statements = [
        ("SELECT n, * FROM d WHERE id = 7", vec![n.clone()]),
        ("SELECT n, * FROM d WHERE n > 1", vec![n.clone()]),
        ("SELECT n, * FROM d WHERE x = 'q'", vec![n.clone()]),
        ("SELECT n, * FROM d LIMIT 1", vec![n.clone()]),
        ("SELECT n, * FROM d WHERE x = 'q' LIMIT 1", vec![n.clone()]),
        ("SELECT n, * FROM c WHERE x = 'q'", vec![n]),
    ];

    // Act
    let wrong = wrong_rows(&fixture, &statements);

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_repeat_the_columns_of_the_table_for_every_star() {
    // Arrange
    let fixture = fixture("star-repeated");

    // Act
    let rows = fixture.rows("SELECT n, *, x, * FROM d");

    // Assert
    let expected = [
        before_table_row(&[Value::Int64(70)]),
        before_table_row(&[text("q")]),
    ];
    assert_eq!(rows, [expected.concat()]);
}

#[test]
fn should_keep_the_columns_of_a_table_without_an_id_after_a_named_column() {
    // Arrange
    let fixture = fixture("star-without-id");

    // Act
    let named = [
        "SELECT x AS id, * FROM g",
        "SELECT y AS id, * FROM g",
        "SELECT x AS id, * FROM g WHERE y = 1",
        "SELECT y, x, * FROM g",
    ]
    .map(|sql| fixture.rows(sql).concat());

    // Assert
    for row in named {
        assert_eq!(row[row.len() - 2..], [text("a"), Value::Int64(1)]);
    }
}

#[test]
fn should_read_the_columns_of_a_view_that_names_a_column_before_a_star() {
    // Arrange
    let fixture = fixture("star-in-view");

    // Act
    let all = fixture.rows("SELECT * FROM v");
    let some = fixture.rows("SELECT id, x FROM v");

    // Assert
    assert_eq!(all, [before_table_row(&[Value::Int64(70)])]);
    assert_eq!(some, [vec![Value::Int64(7), text("q")]]);
}

#[test]
fn should_store_the_columns_of_a_star_after_a_named_column() {
    // Arrange
    let fixture = fixture("star-stored");

    // Act
    let written = fixture.execute("INSERT INTO stored SELECT n, * FROM d");

    // Assert
    assert!(written.is_ok());
    let rows = fixture.rows("SELECT k, id, x, n FROM stored");
    assert_eq!(rows, [before_table_row(&[Value::Int64(70)])]);
}
