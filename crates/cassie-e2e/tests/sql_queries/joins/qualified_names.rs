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
    fixture
        .execute("CREATE TABLE mix (k INT PRIMARY KEY, u BIGINT)")
        .expect("setup");
    fixture
        .execute("INSERT INTO mix VALUES (9, 99)")
        .expect("setup");

    // Act
    let both = fixture.rows(r#"SELECT "Mix".u, mix.u FROM "Mix" CROSS JOIN mix"#);
    let keys = fixture.rows(r#"SELECT mix.k, "Mix".k FROM mix CROSS JOIN "Mix""#);

    // Assert
    assert_eq!(both, vec![vec![Value::Int64(7), Value::Int64(99)]]);
    assert_eq!(keys, vec![vec![Value::Int64(9), Value::Int64(1)]]);
}

#[test]
fn should_refuse_a_table_name_that_from_lists_twice() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2367-repeated-from-table",
        &[
            "CREATE TABLE repeated_from_t (id INT)",
            "INSERT INTO repeated_from_t VALUES (1), (2)",
        ],
    );

    // Act
    let comma = fixture.error("SELECT count(*) FROM repeated_from_t, repeated_from_t");
    let joined = fixture.error("SELECT count(*) FROM repeated_from_t JOIN repeated_from_t ON true");
    let repeated_alias = fixture
        .error("SELECT count(*) FROM repeated_from_t AS x JOIN repeated_from_t AS x ON true");

    // Assert
    assert_eq!(comma.sql_state(), "42712");
    assert_eq!(joined.sql_state(), "42712");
    assert_eq!(repeated_alias.sql_state(), "42712");
}

#[test]
fn should_keep_the_same_table_name_in_different_schemas_distinct() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2367-same-name-different-schemas",
        &[
            "CREATE SCHEMA app",
            "CREATE SCHEMA other",
            "CREATE TABLE app.src (id INT)",
            "CREATE TABLE other.src (id INT)",
            "INSERT INTO app.src VALUES (1)",
            "INSERT INTO other.src VALUES (2)",
        ],
    );

    // Act
    let rows = fixture.rows("SELECT app.src.id, other.src.id FROM app.src CROSS JOIN other.src");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1), Value::Int64(2)]]);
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

#[test]
fn should_join_tables_that_differ_in_case_on_their_qualified_columns() {
    // Arrange
    let fixture = sql_fixture("issue-2111-case-join", SETUP);
    fixture
        .execute("CREATE TABLE mix (k INT PRIMARY KEY, u BIGINT)")
        .expect("setup");
    fixture
        .execute("INSERT INTO mix VALUES (1, 99)")
        .expect("setup");
    let pair = vec![vec![Value::Int64(7), Value::Int64(99)]];

    // Act
    let joined = fixture.rows(r#"SELECT "Mix".u, mix.u FROM "Mix" JOIN mix ON mix.k = "Mix".k"#);
    let aliased =
        fixture.rows(r#"SELECT "Mix".u, mix.u FROM "Mix" AS "Mix" JOIN mix ON "Mix".k = mix.k"#);
    let derived = fixture.rows(
        r#"SELECT a, b FROM (SELECT "Mix".u, mix.u FROM mix JOIN "Mix" ON mix.k = "Mix".k) q(a, b)"#,
    );

    // Assert
    assert_eq!(joined, pair);
    assert_eq!(aliased, pair);
    assert_eq!(derived, pair);
}

#[test]
fn should_refuse_a_quoted_qualifier_of_another_case() {
    // Arrange
    let fixture = sql_fixture("issue-2111-wrong-case", SETUP);

    // Act
    let upper = fixture.execute(r#"SELECT "MIX".u FROM "Mix" JOIN i1 ON i1.id = "Mix".u"#);
    let lower = fixture.execute(r#"SELECT "mix".u FROM "Mix" JOIN i1 ON i1.id = "Mix".u"#);
    let unquoted = fixture.execute(r#"SELECT mix.u FROM "Mix" JOIN i1 ON i1.id = "Mix".u"#);

    // Assert
    assert!(upper.is_err());
    assert!(lower.is_err());
    assert!(unquoted.is_err());
}

#[test]
fn should_keep_a_quoted_table_apart_from_relations_of_its_folded_name() {
    // Arrange
    let fixture = sql_fixture("issue-2111-folded-name", SETUP);
    fixture
        .execute("CREATE TABLE mix (k INT PRIMARY KEY, u BIGINT)")
        .expect("setup");
    fixture
        .execute("INSERT INTO mix VALUES (1, 99)")
        .expect("setup");
    let statements = [
        r#"SELECT mix.u FROM "Mix" JOIN (SELECT 1 AS k, 99 AS u) mix ON mix.k = "Mix".k"#,
        r#"WITH mix AS (SELECT 1 AS k, 99 AS u) SELECT mix.u FROM "Mix" JOIN mix ON mix.k = "Mix".k"#,
        r#"SELECT u FROM mix WHERE EXISTS
           (SELECT 1 FROM "Mix" JOIN i1 ON i1.id = "Mix".u WHERE mix.u = 99)"#,
    ];

    // Act
    let actual = statements.map(|sql| (sql, fixture.rows(sql)));

    // Assert
    assert_eq!(
        actual,
        statements.map(|sql| (sql, vec![vec![Value::Int64(99)]]))
    );
}

#[test]
fn should_type_the_id_of_an_enclosing_with_query_in_a_subquery_join() {
    // Arrange
    let fixture = sql_fixture("issue-2110-enclosing", SETUP);
    let with = "WITH c AS (SELECT * FROM i1)";

    // Act
    let correlated = fixture.rows(&format!(
        "{with} SELECT a.k FROM n1 a WHERE EXISTS \
         (SELECT 1 FROM n1 b JOIN c ON c.id = b.u WHERE b.k = a.k)"
    ));
    let listed = fixture.rows(&format!(
        "{with} SELECT k FROM n1 WHERE k IN (SELECT n1.k FROM n1 JOIN c ON c.id = n1.u)"
    ));

    // Assert
    assert_eq!(correlated, vec![vec![Value::Int64(1)]]);
    assert_eq!(listed, vec![vec![Value::Int64(1)]]);
}
