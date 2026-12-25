//! A subquery in an expression of a query that a write stores reads the same
//! rows as the query around it (#2347). A whole row of a view leaves the hidden
//! row identity out in both, so that equal rows compare equal and no document
//! holds the identity. The expected rows are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE g (x TEXT, y TEXT)",
    "INSERT INTO g VALUES ('a', 'b'), ('c', 'd')",
    "CREATE TABLE k (x TEXT, y TEXT)",
    "INSERT INTO k VALUES ('a', 'k')",
    "CREATE VIEW v AS SELECT * FROM g",
    "CREATE VIEW kv AS SELECT * FROM k",
    "CREATE VIEW compared AS SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i)",
    "CREATE TABLE two (a TEXT, b TEXT)",
    "CREATE TABLE docs (doc TEXT)",
];

/// Queries that give both rows of `g`, and none if their whole rows differ.
const COMPARED: &[&str] = &[
    "SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i)",
    "SELECT x, y FROM v o WHERE NOT (o NOT IN (SELECT i FROM v i))",
    "SELECT x, y FROM v o WHERE to_jsonb(o) IN (SELECT to_jsonb(i) FROM v i)",
    "SELECT x, y FROM v o WHERE o::text = ANY (SELECT i::text FROM v i)",
    "SELECT x, y FROM v o WHERE o IN (SELECT i FROM (SELECT * FROM v) i)",
    "SELECT x, y FROM v o WHERE o IN (SELECT i FROM (SELECT g.* FROM g) i)",
    "SELECT x, y FROM g WHERE EXISTS (SELECT 1 FROM v o WHERE o IN (SELECT i FROM v i))",
    "SELECT x, y FROM (SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i)) s",
    "WITH w AS (SELECT x, y, random() AS r FROM v o WHERE o IN (SELECT i FROM v i)) \
     SELECT w.x, w.y FROM w JOIN w z ON z.r = w.r",
    "SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i) \
     UNION SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i)",
    "SELECT x, y FROM compared",
];

fn read(fixture: &SqlFixture, sql: &str) -> Vec<Vec<Value>> {
    fixture.rows(sql)
}

fn rows(expected: &[[&str; 2]]) -> Vec<Vec<Value>> {
    let row = |row: &[&str; 2]| row.map(|cell| Value::String(cell.to_owned())).to_vec();
    expected.iter().map(row).collect()
}

/// The rows of `two` after `write`.
fn stored(fixture: &SqlFixture, write: &str) -> Result<Vec<Vec<Value>>, String> {
    fixture
        .execute(write)
        .map(|_| read(fixture, "SELECT a, b FROM two ORDER BY a"))
        .map_err(|error| error.to_string())
}

#[test]
fn should_compare_the_whole_rows_of_a_view_in_the_source_of_an_insert() {
    // Arrange
    let fixture = sql_fixture("stored_subqueries_insert", SETUP);

    // Act
    let actual = COMPARED.iter().map(|query| {
        fixture.execute("DELETE FROM two").expect("empty target");
        let outcome = stored(&fixture, &format!("INSERT INTO two {query}"));
        (*query, outcome)
    });
    let actual = actual.collect::<Vec<_>>();

    // Assert
    let both = rows(&[["a", "b"], ["c", "d"]]);
    let expected = COMPARED.iter().map(|query| (*query, Ok(both.clone())));
    assert_eq!(actual, expected.collect::<Vec<_>>());
}

#[test]
fn should_compare_the_whole_rows_of_a_view_in_a_query_that_declares_a_relation() {
    // Arrange
    let fixture = sql_fixture("stored_subqueries_declared", SETUP);
    let query = "SELECT x, y FROM v o WHERE o IN (SELECT i FROM v i)";

    // Act
    fixture
        .execute(&format!("CREATE TABLE made AS {query}"))
        .expect("table");
    fixture
        .execute(&format!("CREATE MATERIALIZED VIEW kept AS {query}"))
        .expect("materialized view");
    let created = read(&fixture, "SELECT x, y FROM kept ORDER BY x");
    fixture
        .execute("REFRESH MATERIALIZED VIEW kept")
        .expect("refresh");

    // Assert
    let both = rows(&[["a", "b"], ["c", "d"]]);
    assert_eq!(read(&fixture, "SELECT x, y FROM made ORDER BY x"), both);
    assert_eq!(created, both);
    assert_eq!(read(&fixture, "SELECT x, y FROM kept ORDER BY x"), both);
}

#[test]
fn should_compare_the_whole_rows_of_a_view_in_a_row_assignment() {
    // Arrange
    let fixture = sql_fixture("stored_subqueries_assigned", SETUP);
    let updates = [
        "UPDATE two SET (a, b) = \
         (SELECT x, y FROM v o WHERE o = (SELECT i FROM v i WHERE i.x = 'c'))",
        "UPDATE two SET (a, b) = \
         (SELECT x, y FROM v o WHERE o = (SELECT i FROM v i WHERE i.x = 'c') AND two.a = 'p')",
    ];

    // Act
    let actual = updates.map(|update| {
        fixture.execute("DELETE FROM two").expect("empty target");
        fixture
            .execute("INSERT INTO two VALUES ('p', 'q')")
            .expect("row to change");
        (update, stored(&fixture, update))
    });

    // Assert
    let expected = updates.map(|update| (update, Ok(rows(&[["c", "d"]]))));
    assert_eq!(actual, expected);
}

#[test]
fn should_compare_the_whole_rows_that_a_write_returns() {
    // Arrange
    let fixture = sql_fixture("stored_subqueries_returned", SETUP);
    let of_a_view = "WITH m AS (UPDATE g SET y = g.y FROM kv s WHERE g.x = s.x RETURNING s.*) \
         INSERT INTO two SELECT o.x, o.y FROM m o WHERE o IN (SELECT i FROM m i)";
    let of_a_table = "WITH m AS (UPDATE g SET y = g.y RETURNING *) \
         INSERT INTO two SELECT o.x, o.y FROM m o WHERE o IN (SELECT i FROM (SELECT * FROM m) i)";

    // Act
    let joined = stored(&fixture, of_a_view);
    fixture.execute("DELETE FROM two").expect("empty target");
    let whole = stored(&fixture, of_a_table);

    // Assert
    assert_eq!(joined, Ok(rows(&[["a", "k"]])));
    assert_eq!(whole, Ok(rows(&[["a", "b"], ["c", "d"]])));
}

#[test]
fn should_keep_the_row_identity_out_of_a_document_that_a_subquery_makes() {
    // Arrange
    let fixture = sql_fixture("stored_subqueries_document", SETUP);
    let writes = [
        "INSERT INTO docs SELECT (SELECT jsonb_agg(i)::text FROM (SELECT * FROM k o) i)",
        "INSERT INTO docs SELECT (SELECT jsonb_agg(i)::text FROM kv i)",
        "WITH m AS (UPDATE k SET y = 'k' RETURNING *) \
         INSERT INTO docs SELECT (SELECT jsonb_agg(i)::text FROM (SELECT * FROM m) i)",
    ];

    // Act
    let actual = writes.map(|write| {
        fixture.execute("DELETE FROM docs").expect("empty target");
        fixture.execute(write).expect(write);
        (write, read(&fixture, "SELECT doc FROM docs"))
    });

    // Assert
    let document = Value::String(r#"[{"x": "a", "y": "k"}]"#.to_owned());
    assert_eq!(
        actual,
        writes.map(|write| (write, vec![vec![document.clone()]]))
    );
}
