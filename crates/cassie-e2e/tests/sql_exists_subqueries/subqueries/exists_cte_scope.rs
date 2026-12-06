use crate::support_sql_fixture::sql_fixture;

#[test]
fn should_bind_exists_subquery_relations_to_enclosing_ctes() {
    // Arrange
    let fixture = sql_fixture(
        "exists_cte_scope",
        &[
            "CREATE TABLE o (k INT)",
            "CREATE TABLE t (a INT)",
            "CREATE TABLE t2 (a INT)",
            "INSERT INTO o (k) VALUES (1)",
            "INSERT INTO t (a) VALUES (5)",
        ],
    );

    // Act
    let shadowing_empty = fixture.rows(
        "WITH t AS (SELECT a FROM t WHERE a = 999) \
             SELECT k FROM o WHERE EXISTS (SELECT 1 FROM t)",
    );
    let shadowing_full = fixture
        .rows("WITH t2 AS (SELECT k AS a FROM o) SELECT k FROM o WHERE EXISTS (SELECT 1 FROM t2)");
    let cte_only = fixture
        .rows("WITH c AS (SELECT k FROM o) SELECT k FROM o WHERE NOT EXISTS (SELECT 1 FROM c)");

    // Assert
    assert_eq!(
        (shadowing_empty.len(), shadowing_full.len(), cte_only.len()),
        (0, 1, 0)
    );
}

#[test]
fn should_leave_a_shadowed_cte_available_to_the_outer_query() {
    // Arrange
    use cassie::types::Value;
    let fixture = sql_fixture("nested-with-lexical-scope", &[]);

    // Act
    let rows = fixture.rows(
        "WITH src AS (SELECT 1 AS k), \
              nested AS (WITH src AS (SELECT 2 AS k) SELECT k FROM src) \
         SELECT src.k, nested.k FROM src CROSS JOIN nested",
    );

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1), Value::Int64(2)]]);
}

#[test]
fn should_evaluate_correlated_cte_bodies_against_each_ancestor_row() {
    // Arrange
    use cassie::types::Value;
    let fixture = sql_fixture(
        "correlated-with-ancestor",
        &[
            "CREATE TABLE outer_values (a INT)",
            "INSERT INTO outer_values VALUES (1), (2)",
        ],
    );

    // Act
    let exists = fixture.rows(
        "SELECT l.a FROM outer_values AS l WHERE EXISTS (\
            WITH q AS (SELECT 1 AS n WHERE l.a = 1) SELECT n FROM q\
         ) ORDER BY l.a",
    );
    let scalar = fixture.rows(
        "SELECT l.a FROM outer_values AS l WHERE (\
            WITH q AS (SELECT 1 AS n WHERE l.a = 1) SELECT n FROM q\
         )::int = 1 ORDER BY l.a",
    );

    // Assert
    assert_eq!(exists, vec![vec![Value::Int64(1)]]);
    assert_eq!(scalar, exists);
}
