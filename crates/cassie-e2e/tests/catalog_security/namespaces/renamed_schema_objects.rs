//! Functions, procedures and types of a schema that is renamed or dropped.

use crate::support_sql_script::{on, sql, Database, Step};

const SETUP: &[&str] = &[
    "CREATE SCHEMA s1",
    "CREATE SCHEMA o",
    "CREATE FUNCTION h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 1'",
    "CREATE FUNCTION s1.h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 100'",
    "CREATE PROCEDURE s1.p() LANGUAGE SQL AS 'SELECT 1'",
    "CREATE TYPE s1.mood AS ENUM ('sad', 'ok')",
    "CREATE TYPE s1.pair AS (a INT, b TEXT)",
    "CREATE DOMAIN s1.pos AS INT CHECK (VALUE > 0)",
    "CREATE DOMAIN o.feeling AS s1.mood CHECK (VALUE <> 'sad'::s1.mood)",
    "CREATE TABLE s1.t (m s1.mood, p s1.pair, d s1.pos, f o.feeling, CHECK (m = 'ok'::s1.mood))",
    "INSERT INTO s1.t VALUES ('ok', ROW(1, 'x'), 5, 'ok')",
    "CREATE VIEW o.v AS SELECT s1.h(d) AS h, 'sad'::s1.mood AS m, p, d, ROW(2, 'y')::s1.pair AS q FROM s1.t WHERE m = 'ok'::s1.mood",
    "CREATE MATERIALIZED VIEW o.w AS SELECT s1.h(d) AS h, m FROM s1.t WHERE m = 'ok'::s1.mood",
];

/// The statements that find every object under the new name of the schema.
fn finds_all_in_s2(on_step: impl Fn(&str) -> Step) -> Vec<Step> {
    vec![
        on_step("SELECT s2.h(1), 'sad'::s2.mood, (ROW(3, 'z')::s2.pair).b, 7::s2.pos")
            .returns(&["101|sad|z|7"]),
        on_step("CALL s2.p()").succeeds(),
        on_step("SELECT * FROM s2.t").returns(&["ok|(1,x)|5|ok"]),
        on_step("SELECT * FROM o.v").returns(&["105|sad|(1,x)|5|(2,y)"]),
        on_step("REFRESH MATERIALIZED VIEW o.w").succeeds(),
        on_step("SELECT * FROM o.w").returns(&["105|ok"]),
        on_step("SELECT pg_typeof(m), pg_typeof(p), pg_typeof(d) FROM s2.t")
            .returns(&["s2.mood|s2.pair|s2.pos"]),
        on_step("INSERT INTO s2.t (m) VALUES ('sad')").fails("23514"),
        on_step("INSERT INTO s2.t (d) VALUES (-1)").fails("23514"),
        on_step("INSERT INTO s2.t (f) VALUES ('sad')").fails("23514"),
    ]
}

/// Refs #2785.
#[test]
fn should_find_every_routine_or_type_under_the_new_name_of_its_schema() {
    // Arrange
    let mut database = Database::with(SETUP);
    let mut script = vec![sql("ALTER SCHEMA s1 RENAME TO s2").succeeds()];
    script.extend(finds_all_in_s2(sql));
    script.extend(finds_all_in_s2(|text| on("other", text)));
    script.extend([
        sql("SELECT s1.h(1)").fails("42883"),
        sql("SELECT 'ok'::s1.mood").fails("42704"),
        sql("SET search_path TO s2, public").succeeds(),
        sql("SELECT h(1), 'sad'::mood").returns(&["101|sad"]),
    ]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2785.
#[test]
fn should_restore_the_old_names_when_a_schema_rename_is_rolled_back() {
    // Arrange
    let mut database = Database::with(SETUP);
    let script = [
        sql("BEGIN").succeeds(),
        sql("ALTER SCHEMA s1 RENAME TO s2").succeeds(),
        sql("SELECT s2.h(1), 'sad'::s2.mood").returns(&["101|sad"]),
        sql("ROLLBACK").succeeds(),
        sql("SELECT s1.h(1), 'sad'::s1.mood").returns(&["101|sad"]),
        sql("SELECT h, m FROM o.v").returns(&["105|sad"]),
        sql("SELECT s2.h(1)").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2785.
#[test]
fn should_drop_the_routines_of_a_dropped_schema_for_every_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE FUNCTION s1.h(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 100'",
        "CREATE PROCEDURE s1.p() LANGUAGE SQL AS 'SELECT 1'",
    ]);
    let script = [
        sql("DROP SCHEMA s1 CASCADE").succeeds(),
        sql("SELECT s1.h(1)").fails("42883"),
        on("other", "SELECT s1.h(1)").fails("42883"),
        on("other", "CALL s1.p()").fails("42883"),
        sql("SELECT count(*) FROM pg_proc WHERE proname IN ('h', 'p')").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2785.
#[test]
fn should_rename_what_a_view_with_casts_uses_in_another_database() {
    // Arrange
    let mut database = Database::with(&["CREATE DATABASE app"]);
    let script = [
        "CREATE SCHEMA s1",
        "CREATE TYPE s1.mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE s1.t (a INT, m s1.mood)",
        "INSERT INTO s1.t VALUES (1, 'ok')",
        "CREATE VIEW v AS SELECT a, 'sad'::s1.mood AS m FROM s1.t WHERE m = 'ok'::s1.mood",
        "ALTER TABLE s1.t RENAME TO t2",
        "ALTER TABLE s1.t2 RENAME COLUMN a TO b",
        "ALTER SCHEMA s1 RENAME TO s2",
    ]
    .into_iter()
    .map(|text| on("app", text).in_database("app").succeeds())
    .chain([on("app", "SELECT * FROM v")
        .in_database("app")
        .returns(&["1|sad"])])
    .collect::<Vec<_>>();

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2791.
#[test]
fn should_leave_the_objects_of_a_schema_whose_name_differs_in_case() {
    // Arrange
    let unharmed = [
        sql("SELECT a FROM \"S1\".t").returns(&["1"]),
        sql("SELECT a FROM \"S1\".v").returns(&["1"]),
        sql("SELECT a FROM \"S1\".m").returns(&["1"]),
        sql("SET search_path TO \"S1\"").succeeds(),
        sql("SELECT f()").returns(&["5"]),
        sql("SET search_path TO public").succeeds(),
        sql("SELECT 'x'::\"S1\".e, ROW(1)::\"S1\".c").returns(&["x|(1)"]),
        sql("SELECT 1::\"S1\".d").fails("23514"),
        sql("CALL \"S1\".p()").succeeds(),
        sql("SELECT currval('\"S1\".q')").returns(&["1"]),
        sql("INSERT INTO \"S1\".t VALUES (1)").fails("23505"),
    ];
    let changes: [&[&str]; 5] = [
        &["DROP SCHEMA s1 CASCADE"],
        &["DROP TABLE s1.t", "DROP SCHEMA s1"],
        &["ALTER SCHEMA s1 RENAME TO s2"],
        &["ALTER SCHEMA s1 RENAME TO s2", "DROP SCHEMA s2 CASCADE"],
        &[
            "CREATE SCHEMA s3",
            "ALTER TABLE s1.t SET SCHEMA s3",
            "DROP SCHEMA s1",
        ],
    ];
    let mut harmed = Vec::new();

    // Act
    for change in changes {
        let mut database = Database::with(&[
            "CREATE SCHEMA s1",
            "CREATE SCHEMA \"S1\"",
            "CREATE TABLE s1.t (a INT)",
            "CREATE TABLE \"S1\".t (a INT PRIMARY KEY)",
            "INSERT INTO \"S1\".t VALUES (1)",
            "CREATE VIEW \"S1\".v AS SELECT a FROM \"S1\".t",
            "CREATE MATERIALIZED VIEW \"S1\".m AS SELECT a FROM \"S1\".t",
            "CREATE FUNCTION \"S1\".f() RETURNS INT LANGUAGE SQL AS 'SELECT 5'",
            "CREATE PROCEDURE \"S1\".p() LANGUAGE SQL AS 'SELECT 1'",
            "CREATE TYPE \"S1\".e AS ENUM ('x')",
            "CREATE TYPE \"S1\".c AS (n INT)",
            "CREATE DOMAIN \"S1\".d AS INT CHECK (VALUE > 3)",
            "CREATE SEQUENCE \"S1\".q",
            "SELECT nextval('\"S1\".q')",
        ]);
        let script = change
            .iter()
            .map(|text| sql(text).succeeds())
            .collect::<Vec<_>>();
        let found = database.differences(&script) + &database.differences(&unharmed);
        if !found.is_empty() {
            harmed.push(format!("{change:?}: {found}"));
        }
    }

    // Assert
    assert!(harmed.is_empty(), "{}", harmed.join("\n"));
}

/// Refs #2785.
#[test]
fn should_rename_the_schema_of_columns_that_a_stored_query_names_with_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s2",
        "CREATE TABLE s2.t (id INT PRIMARY KEY, a INT)",
        "CREATE TABLE u (id INT PRIMARY KEY)",
        "INSERT INTO s2.t VALUES (1, 2)",
        "INSERT INTO u VALUES (1)",
        "CREATE VIEW v AS SELECT s2.t.a FROM s2.t JOIN u ON s2.t.id = u.id",
        "CREATE MATERIALIZED VIEW joined AS SELECT s2.t.a FROM s2.t JOIN u ON s2.t.id = u.id",
        "CREATE MATERIALIZED VIEW inner_reference AS \
         SELECT id FROM u WHERE EXISTS (SELECT 1 FROM s2.t WHERE s2.t.id = u.id)",
    ]);
    let script = [
        sql("ALTER SCHEMA s2 RENAME TO s5").succeeds(),
        sql("UPDATE s5.t SET a = 3").succeeds(),
        sql("REFRESH MATERIALIZED VIEW joined").succeeds(),
        sql("REFRESH MATERIALIZED VIEW inner_reference").succeeds(),
        sql("SELECT a FROM v").returns(&["3"]),
        sql("SELECT a FROM joined").returns(&["3"]),
        sql("SELECT id FROM inner_reference").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
