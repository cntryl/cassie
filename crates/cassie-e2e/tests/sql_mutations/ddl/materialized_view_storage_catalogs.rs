//! The tables that hold the rows of a materialized view are not listed by the
//! PostgreSQL catalogs (#2161). Expected rows are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const TABLE: &str = "CREATE TABLE plain (a INT, b TEXT)";
const VIEW: &str = "CREATE MATERIALIZED VIEW mv AS SELECT a, b FROM plain";

fn names(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .into_iter()
        .map(|row| match &row[0] {
            Value::String(name) => name.clone(),
            other => panic!("expected a name, got {other:?}"),
        })
        .collect()
}

fn attributes(fixture: &SqlFixture) -> Value {
    fixture.rows("SELECT count(*) FROM pg_attribute")[0][0].clone()
}

/// The listings that could name a table of the view: none does but `pg_class`,
/// and it names the view alone.
fn listings(fixture: &SqlFixture) -> [Vec<String>; 4] {
    [
        "SELECT relname FROM pg_class WHERE relname LIKE '%mv%'",
        "SELECT table_name FROM information_schema.tables WHERE table_name LIKE '%mv%'",
        "SELECT table_name FROM information_schema.columns WHERE table_name LIKE '%mv%'",
        "SELECT tablename FROM pg_tables WHERE tablename LIKE '%mv%'",
    ]
    .map(|sql| names(fixture, sql))
}

fn only_the_view() -> [Vec<String>; 4] {
    [vec!["mv".to_owned()], Vec::new(), Vec::new(), Vec::new()]
}

#[test]
fn should_list_only_the_materialized_view_in_the_catalogs() {
    // Arrange
    let fixture = sql_fixture("matview-storage-listing", &[TABLE]);
    let before = attributes(&fixture);

    // Act
    fixture.execute(VIEW).expect("create");

    // Assert: the view adds its own two attributes and no others.
    assert_eq!(listings(&fixture), only_the_view());
    let Value::Int64(before) = before else {
        panic!("count");
    };
    assert_eq!(attributes(&fixture), Value::Int64(before + 2));
}

#[test]
fn should_keep_the_tables_of_a_refreshed_view_unlisted() {
    // Arrange
    let fixture = sql_fixture("matview-storage-refreshed", &[TABLE, VIEW]);

    // Act
    fixture
        .execute("REFRESH MATERIALIZED VIEW mv")
        .expect("refresh");

    // Assert
    assert_eq!(listings(&fixture), only_the_view());
}

// Control: an ordinary table stays listed, and the view is still read.
#[test]
fn should_keep_listing_an_ordinary_table_beside_a_view() {
    // Arrange
    let fixture = sql_fixture(
        "matview-storage-control",
        &[TABLE, "INSERT INTO plain VALUES (1, 'x')", VIEW],
    );
    let sql = "SELECT table_name FROM information_schema.tables WHERE table_name = 'plain'";

    // Act
    let listed = names(&fixture, sql);
    let rows = fixture.rows("SELECT a, b FROM mv");

    // Assert
    assert_eq!(listed, ["plain"]);
    assert_eq!(
        rows,
        vec![vec![Value::Int64(1), Value::String("x".to_owned())]]
    );
}
