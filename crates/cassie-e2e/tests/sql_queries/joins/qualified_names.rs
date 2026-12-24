//! A join resolves a quoted table name as a qualifier (#2111) and types the
//! `id` of a `WITH` query by its declaration (#2110).

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

const SETUP: &[&str] = &[
    "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
    "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
    r#"CREATE TABLE "Mix" (k INT PRIMARY KEY, u BIGINT)"#,
    "INSERT INTO n1 VALUES (1, 7)",
    "INSERT INTO i1 VALUES (7, 'ann')",
    r#"INSERT INTO "Mix" VALUES (1, 7)"#,
];

fn ann() -> Value {
    Value::String("ann".to_owned())
}

#[test]
fn should_resolve_a_quoted_table_name_qualifier_in_a_join() {
    // Arrange
    let fixture = sql_fixture("issue-2111-quoted", SETUP);

    // Act
    let joined = fixture.rows(r#"SELECT i1.email FROM "Mix" JOIN i1 ON i1.id = "Mix".u"#);
    let reversed = fixture.rows(r#"SELECT "Mix".u FROM i1 JOIN "Mix" ON i1.id = "Mix".u"#);
    let clauses = fixture.rows(
        r#"SELECT "Mix".k, count(*) FROM "Mix" JOIN i1 ON i1.id = "Mix".u
           WHERE "Mix".k = 1 GROUP BY "Mix".k ORDER BY "Mix".k"#,
    );
    let star = fixture.rows(r#"SELECT "Mix".*, i1.email FROM "Mix" JOIN i1 ON i1.id = "Mix".u"#);
    let single = fixture.rows(r#"SELECT "Mix".u FROM "Mix""#);

    // Assert
    assert_eq!(joined, vec![vec![ann()]]);
    assert_eq!(reversed, vec![vec![Value::Int64(7)]]);
    assert_eq!(clauses, vec![vec![Value::Int64(1), Value::Int64(1)]]);
    assert_eq!(star, vec![vec![Value::Int64(1), Value::Int64(7), ann()]]);
    assert_eq!(single, vec![vec![Value::Int64(7)]]);
}

#[test]
fn should_keep_tables_apart_whose_names_differ_in_case() {
    // Arrange
    let fixture = sql_fixture("issue-2111-case-twins", SETUP);
    fixture.rows("CREATE TABLE mix (k INT PRIMARY KEY, u BIGINT)");
    fixture.rows("INSERT INTO mix VALUES (9, 99)");

    // Act
    let both = fixture.rows(r#"SELECT "Mix".u, mix.u FROM "Mix" CROSS JOIN mix"#);
    let keys = fixture.rows(r#"SELECT mix.k, "Mix".k FROM mix CROSS JOIN "Mix""#);

    // Assert
    assert_eq!(both, vec![vec![Value::Int64(7), Value::Int64(99)]]);
    assert_eq!(keys, vec![vec![Value::Int64(9), Value::Int64(1)]]);
}

#[test]
fn should_compare_the_declared_id_of_a_with_query_to_an_aliased_table() {
    // Arrange
    let fixture = sql_fixture("issue-2110-cte-id", SETUP);
    let with = "WITH c AS (SELECT * FROM i1)";

    // Act
    let inner = fixture.rows(&format!(
        "{with} SELECT a.k, c.email FROM n1 a JOIN c ON c.id = a.u"
    ));
    let left = fixture.rows(&format!(
        "{with} SELECT a.k, c.email FROM n1 a LEFT JOIN c ON c.id = a.u"
    ));
    let three = fixture.rows(&format!(
        "{with} SELECT a.k, c.email FROM n1 a JOIN n1 b ON b.k = a.k JOIN c ON c.id = b.u"
    ));
    let filtered = fixture.rows(&format!(
        "{with} SELECT a.k, c.email FROM n1 a, c WHERE c.id = a.u"
    ));
    let nested = fixture.rows(&format!(
        "{with} SELECT * FROM (SELECT a.k, c.email FROM n1 a JOIN c ON c.id = a.u) q"
    ));
    let described = fixture
        .execute(&format!(
            "{with} SELECT c.id FROM n1 a JOIN c ON c.id = a.u"
        ))
        .expect("described id");

    // Assert
    let row = vec![vec![Value::Int64(1), ann()]];
    assert_eq!(inner, row);
    assert_eq!(left, row);
    assert_eq!(three, row);
    assert_eq!(filtered, row);
    assert_eq!(nested, row);
    assert_eq!(described.columns()[0].type_oid, 23);
    assert_eq!(described.rows(), &[vec![Value::Int64(7)]]);
}
