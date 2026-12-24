//! Property graph mappings follow columns by their exact names.
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const TAGS: &str = "SELECT * FROM GRAPH_TABLE(g MATCH (n IS node) COLUMNS (n.tag AS tag)) AS t";

fn graph_over_upper_column(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE v (id INT PRIMARY KEY, k TEXT, \"K\" TEXT)",
            "CREATE TABLE e (id INT PRIMARY KEY, a INT, b INT)",
            "INSERT INTO v VALUES (1, 'low', 'up')",
            "CREATE PROPERTY GRAPH g VERTEX TABLES (v AS n KEY (id) \
             LABEL node PROPERTIES (\"K\" AS tag)) EDGE TABLES (e AS l KEY (id) \
             SOURCE KEY (a) REFERENCES n (id) DESTINATION KEY (b) REFERENCES n (id) \
             LABEL edge PROPERTIES (id))",
        ],
    )
}

#[test]
fn should_keep_a_graph_property_on_its_column_when_renaming_the_case_twin() {
    // Arrange
    let fixture = graph_over_upper_column("graph-rename-twin");

    // Act
    let _ = fixture.rows("ALTER TABLE v RENAME COLUMN k TO m");

    // Assert
    assert_eq!(fixture.rows(TAGS), vec![vec![Value::String("up".into())]]);
}

#[test]
fn should_allow_dropping_the_case_twin_of_a_mapped_column() {
    // Arrange
    let fixture = graph_over_upper_column("graph-drop-twin");

    // Act
    let dropped = fixture.execute("ALTER TABLE v DROP COLUMN k");

    // Assert
    assert!(dropped.is_ok(), "{dropped:?}");
    assert_eq!(fixture.rows(TAGS), vec![vec![Value::String("up".into())]]);
}
