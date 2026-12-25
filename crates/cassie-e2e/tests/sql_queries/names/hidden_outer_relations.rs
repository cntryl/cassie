//! A name in a subquery belongs to the closest query whose `FROM` has its
//! relation. When that relation lacks the column, the query is refused; a
//! column of the outer row is not taken instead.

use super::support_sql_fixture::sql_fixture;

const SETUP: &[&str] = &[
    "CREATE TABLE held (c1 TEXT, c2 TEXT)",
    "INSERT INTO held VALUES ('a', 'b')",
    "CREATE TABLE src (x TEXT, y INT)",
    "INSERT INTO src VALUES ('sx', 1)",
];

/// The queries that are not refused with `state`, with what happened.
fn unlike(state: &str, queries: &[&str]) -> Vec<String> {
    let fixture = sql_fixture("hidden-outer-relations", SETUP);
    queries
        .iter()
        .filter_map(|sql| match fixture.execute(sql) {
            Ok(result) => Some(format!("{:?}: {sql}", result.rows())),
            Err(error) if error.sql_state() == state => None,
            Err(error) => Some(format!("{} {error}: {sql}", error.sql_state())),
        })
        .collect()
}

#[test]
fn should_refuse_a_column_that_the_relation_of_a_subquery_lacks() {
    // Arrange
    let queries = [
        "SELECT (SELECT held.c2 FROM (SELECT x FROM src) held) FROM held",
        "SELECT (SELECT (SELECT held.c2 FROM src q) FROM (SELECT x FROM src) held) FROM held",
        "SELECT (SELECT (SELECT held.c2) FROM src held) FROM held",
        "SELECT c1 FROM held WHERE EXISTS (SELECT 1 FROM (SELECT x FROM src) z WHERE z.c2 = 'b')",
        "SELECT c1 FROM held WHERE 'b' IN (SELECT z.c2 FROM (SELECT x FROM src) z)",
        "SELECT c1 FROM held WHERE EXISTS (WITH z AS (SELECT x FROM src) SELECT 1 FROM z WHERE z.c2 = held.c2)",
        "SELECT x FROM src s WHERE EXISTS (SELECT 1 FROM (SELECT y FROM src) s WHERE s.x = 'sx')",
    ];

    // Act
    let other = unlike("42703", &queries);

    // Assert
    assert_eq!(other, Vec::<String>::new());
}

#[test]
fn should_refuse_a_column_that_two_relations_of_a_subquery_have() {
    // Arrange
    let query = "SELECT (SELECT c1 FROM (SELECT x AS c1 FROM src) z, (SELECT x AS c1 FROM src) w) FROM held";

    // Act
    let other = unlike("42702", &[query]);

    // Assert
    assert_eq!(other, Vec::<String>::new());
}
