//! Stored definitions of an older version. Its column alias lists named the
//! hidden row identity of a table without an `id` too, so a definition whose
//! list passes over one is refused instead of read with other columns.

use cassie::app::Cassie;
use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// The version that an earlier release wrote on a view or projection.
const EARLIER_VERSION: u32 = 1;

const SETUP: &[&str] = &[
    "CREATE TABLE ot (k INT, u INT, w TEXT)",
    "INSERT INTO ot VALUES (1, 10, 'one'), (2, 20, 'two')",
    "CREATE TABLE od (id INT PRIMARY KEY, u INT)",
    "INSERT INTO od VALUES (1, 5)",
    "CREATE TABLE sink (n INT)",
];

/// Views of which an older version read other columns.
const LISTED: &[(&str, &str)] = &[
    ("v1", "SELECT a, b FROM ot x(a, b)"),
    ("v2", "SELECT * FROM ot x(a, b)"),
    ("v3", "SELECT b FROM (SELECT * FROM ot) x(a, b)"),
    (
        "v4",
        "WITH c(a, b) AS (SELECT * FROM ot) SELECT a, b FROM c",
    ),
    ("v6", "SELECT x.b FROM ot x(a, b) WHERE x.a IS NOT NULL"),
    ("v7", "SELECT b FROM ot x(a, b) ORDER BY a LIMIT 1"),
    ("v8", "SELECT count(*) AS n FROM ot x(a, b) WHERE b > 1"),
    ("v9", "SELECT (SELECT max(b) FROM ot x(a, b)) AS n FROM od"),
    (
        "va",
        "SELECT u FROM od WHERE EXISTS (SELECT 1 FROM ot x(a, b) WHERE b > 1)",
    ),
];

struct Directory(String);

impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove closed older-definition fixture");
    }
}

/// Rewrites the record of the view `name` as an earlier version wrote it.
pub(super) fn age_view(cassie: &Cassie, name: &str) {
    let mut view = cassie.catalog.get_view(name).expect("view");
    view.definition_semantics_version = EARLIER_VERSION;
    cassie.midge.put_view(&view).expect("store an earlier view");
    cassie.catalog.register_view(view);
}

pub(super) fn age_projection(cassie: &Cassie, name: &str) {
    let mut metadata = cassie
        .catalog
        .get_materialized_projection(name)
        .expect("projection");
    metadata
        .materialized
        .as_mut()
        .expect("definition")
        .definition_semantics_version = EARLIER_VERSION;
    cassie
        .midge
        .put_projection_metadata(&metadata)
        .expect("store an earlier projection");
    cassie.catalog.register_projection_metadata(metadata);
}

/// An earlier version wrote no version on a function or procedure.
fn without_version(record: &impl serde::Serialize) -> serde_json::Value {
    let mut value = serde_json::to_value(record).expect("routine record");
    value
        .as_object_mut()
        .expect("routine object")
        .remove("definition_semantics_version");
    value
}

pub(super) fn age_function(cassie: &Cassie, name: &str) {
    let function = cassie.catalog.get_function(name).expect("function");
    let function: cassie::catalog::FunctionMeta =
        serde_json::from_value(without_version(&function)).expect("earlier function");
    cassie
        .midge
        .put_function(&function)
        .expect("store an earlier function");
    cassie.catalog.register_function(function);
}

pub(super) fn age_procedure(cassie: &Cassie, name: &str) {
    let procedure = cassie.catalog.get_procedure(name).expect("procedure");
    let procedure: cassie::catalog::ProcedureMeta =
        serde_json::from_value(without_version(&procedure)).expect("earlier procedure");
    cassie
        .midge
        .put_procedure(&procedure)
        .expect("store an earlier procedure");
    cassie.catalog.register_procedure(procedure);
}

pub(super) fn create_views(fixture: &SqlFixture, views: &[(&str, &str)]) {
    for (name, query) in views {
        let sql = format!("CREATE VIEW {name} AS {query}");
        fixture.execute(&sql).expect(&sql);
    }
}

pub(super) fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    fixture.error(sql).descriptor().sql_state
}

pub(super) fn ints(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .copied()
        .map(|value| vec![Value::Int64(value)])
        .collect()
}

#[test]
fn should_refuse_an_older_view_whose_list_passes_over_a_row_identity() {
    // Arrange
    let fixture = sql_fixture("older-definition-refused", SETUP);
    create_views(&fixture, LISTED);
    for (name, _) in LISTED {
        age_view(&fixture.cassie, name);
    }

    // Act
    let errors = LISTED
        .iter()
        .map(|(name, _)| fixture.error(&format!("SELECT * FROM {name}")))
        .collect::<Vec<_>>();

    // Assert
    for ((name, _), error) in LISTED.iter().zip(errors) {
        let message = error.to_string();
        assert_eq!(error.descriptor().sql_state, "0A000", "{name}: {message}");
        assert!(
            message.contains(name) && message.contains("older version"),
            "{name}: {message}"
        );
    }
}

#[test]
fn should_refuse_an_older_star_view_with_a_different_stored_width_before_reading_rows() {
    // Arrange
    let fixture = sql_fixture("older-star-width", &["CREATE TABLE empty_table (a TEXT)"]);
    create_views(&fixture, &[("old_star", "SELECT * FROM empty_table")]);
    let mut view = fixture.cassie.catalog.get_view("old_star").expect("view");
    view.definition_semantics_version = EARLIER_VERSION;
    view.schema.fields.insert(
        0,
        cassie::types::FieldSchema {
            name: "id".to_owned(),
            data_type: cassie::types::DataType::Text,
            nullable: true,
        },
    );
    fixture.cassie.catalog.register_view(view);

    // Act
    let error = fixture.error("SELECT * FROM old_star");

    // Assert
    assert_eq!(error.descriptor().sql_state, "0A000");
    assert!(error.to_string().contains("older version"));
}

#[test]
fn should_read_an_older_view_whose_list_passes_over_no_row_identity() {
    // Arrange
    let fixture = sql_fixture("older-definition-unchanged", SETUP);
    let views = [
        ("p1", "SELECT k FROM ot", "SELECT k FROM p1 ORDER BY k"),
        (
            "p2",
            "SELECT a FROM od x(a, b)",
            "SELECT a FROM p2 ORDER BY a",
        ),
        (
            "p3",
            "SELECT a FROM (SELECT k, u FROM ot) x(a)",
            "SELECT a FROM p3 ORDER BY a",
        ),
        ("p4", "SELECT * FROM p1", "SELECT k FROM p4 ORDER BY k"),
        (
            "p5",
            "WITH c(a) AS (SELECT k FROM ot) SELECT a FROM c",
            "SELECT a FROM p5 ORDER BY a",
        ),
    ];
    create_views(&fixture, &views.map(|(name, query, _)| (name, query)));
    for (name, _, _) in views {
        age_view(&fixture.cassie, name);
    }

    // Act
    let rows = views.map(|(name, _, read)| (name, fixture.rows(read)));

    // Assert
    assert_eq!(
        rows,
        [
            ("p1", ints(&[1, 2])),
            ("p2", ints(&[1])),
            ("p3", ints(&[1, 2])),
            ("p4", ints(&[1, 2])),
            ("p5", ints(&[1, 2])),
        ]
    );
}

#[test]
fn should_refuse_a_view_that_reads_a_refused_view() {
    // Arrange
    let fixture = sql_fixture("older-definition-nested", SETUP);
    create_views(
        &fixture,
        &[
            ("v1", "SELECT a, b FROM ot x(a, b)"),
            ("current_outer", "SELECT * FROM v1"),
            ("older_outer", "SELECT a FROM v1"),
        ],
    );
    age_view(&fixture.cassie, "v1");
    age_view(&fixture.cassie, "older_outer");

    // Act
    let states = [
        "SELECT * FROM current_outer",
        "SELECT * FROM older_outer",
        "CREATE VIEW over_it AS SELECT * FROM v1",
    ]
    .map(|sql| (sql, state(&fixture, sql)));

    // Assert
    assert_eq!(states.map(|(_, state)| state), ["0A000"; 3], "{states:?}");
}

#[test]
fn should_refuse_a_refused_view_in_every_statement() {
    // Arrange
    let fixture = sql_fixture("older-definition-statements", SETUP);
    create_views(&fixture, &[("v1", "SELECT a, b FROM ot x(a, b)")]);
    age_view(&fixture.cassie, "v1");

    // Act
    let states = [
        "EXPLAIN SELECT * FROM v1",
        "SELECT u FROM od WHERE EXISTS (SELECT 1 FROM v1)",
        "SELECT (SELECT count(*) FROM v1) FROM od",
        "WITH q AS (SELECT * FROM v1) SELECT * FROM q",
        "INSERT INTO sink SELECT a FROM v1",
        "SELECT od.u FROM od JOIN v1 ON v1.a = od.id",
    ]
    .map(|sql| (sql, state(&fixture, sql)));

    // Assert
    assert_eq!(states.map(|(_, state)| state), ["0A000"; 6], "{states:?}");
    assert_eq!(fixture.rows("SELECT n FROM sink"), ints(&[]));
}

#[test]
fn should_read_a_refused_view_once_it_is_created_again() {
    // Arrange
    let fixture = sql_fixture("older-definition-recreated", SETUP);
    create_views(&fixture, &[("v1", "SELECT a, b FROM ot x(a, b)")]);
    age_view(&fixture.cassie, "v1");

    // Act
    fixture
        .execute("DROP VIEW v1")
        .expect("drop the older view");
    create_views(&fixture, &[("v1", "SELECT a, b FROM ot x(a, b)")]);
    let rows = fixture.rows("SELECT a, b FROM v1 ORDER BY a");

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(20)],
        ]
    );
}

#[test]
fn should_keep_the_built_rows_of_an_older_projection_that_cannot_be_rebuilt() {
    // Arrange
    let fixture = sql_fixture("older-definition-projection", SETUP);
    fixture
        .execute("CREATE MATERIALIZED PROJECTION om AS SELECT b FROM ot x(a, b)")
        .expect("projection");
    fixture
        .execute("CREATE MATERIALIZED VIEW ov AS SELECT b FROM ot x(a, b)")
        .expect("materialized view");
    age_projection(&fixture.cassie, "om");
    age_projection(&fixture.cassie, "ov");

    // Act
    let states = [
        "REFRESH MATERIALIZED PROJECTION om",
        "ALTER MATERIALIZED PROJECTION om BUILD VERSION",
        "REFRESH MATERIALIZED VIEW ov",
    ]
    .map(|sql| (sql, state(&fixture, sql)));
    let projected = fixture.rows("SELECT b FROM om ORDER BY b");
    let viewed = fixture.rows("SELECT b FROM ov ORDER BY b");
    let dropped = [
        "DROP MATERIALIZED PROJECTION om",
        "DROP MATERIALIZED VIEW ov",
    ]
    .map(|sql| fixture.execute(sql).is_ok());

    // Assert
    assert_eq!(states.map(|(_, state)| state), ["0A000"; 3], "{states:?}");
    assert_eq!(projected, ints(&[10, 20]));
    assert_eq!(viewed, ints(&[10, 20]));
    assert_eq!(dropped, [true; 2]);
}

#[test]
fn should_refuse_an_older_function_whose_body_holds_such_a_list() {
    // Arrange
    let fixture = sql_fixture("older-definition-function", SETUP);
    for sql in [
        "INSERT INTO sink VALUES (0)",
        "CREATE FUNCTION first_u() RETURNS INT \
         AS '(SELECT b FROM ot x(a, b) ORDER BY a LIMIT 1)'",
        "CREATE FUNCTION second_u() RETURNS INT AS 'first_u()'",
    ] {
        fixture.execute(sql).expect(sql);
    }
    age_function(&fixture.cassie, "first_u");

    // Act
    let states = [
        "SELECT first_u()",
        "SELECT second_u()",
        "SELECT n FROM sink WHERE n < first_u()",
        "UPDATE sink SET n = first_u()",
        "DELETE FROM sink WHERE n < first_u()",
        "INSERT INTO sink VALUES (first_u())",
    ]
    .map(|sql| (sql, state(&fixture, sql)));
    let kept = fixture.rows("SELECT n FROM sink");
    fixture
        .execute(
            "CREATE OR REPLACE FUNCTION first_u() RETURNS INT \
             AS '(SELECT b FROM ot x(a, b) ORDER BY a LIMIT 1)'",
        )
        .expect("replace the older function");
    let replaced = fixture.rows("SELECT first_u()");

    // Assert
    assert_eq!(states.map(|(_, state)| state), ["0A000"; 6], "{states:?}");
    assert_eq!(kept, ints(&[0]));
    assert_eq!(replaced, ints(&[10]));
}

#[test]
fn should_refuse_an_older_procedure_whose_body_holds_such_a_list() {
    // Arrange
    let fixture = sql_fixture("older-definition-procedure", SETUP);
    for sql in [
        "INSERT INTO sink VALUES (1)",
        "CREATE PROCEDURE fill_sink() AS 'INSERT INTO sink SELECT b FROM ot x(a, b)'",
        "CREATE PROCEDURE prune_sink() \
         AS 'DELETE FROM sink WHERE n IN (SELECT b FROM ot x(a, b))'",
    ] {
        fixture.execute(sql).expect(sql);
    }
    age_procedure(&fixture.cassie, "fill_sink");
    age_procedure(&fixture.cassie, "prune_sink");

    // Act
    let states = ["CALL fill_sink()", "CALL prune_sink()"].map(|sql| (sql, state(&fixture, sql)));
    let kept = fixture.rows("SELECT n FROM sink");

    // Assert
    assert_eq!(states.map(|(_, state)| state), ["0A000"; 2], "{states:?}");
    assert_eq!(kept, ints(&[1]));
}

#[test]
fn should_record_the_column_list_rule_on_a_new_definition() {
    // Arrange
    let fixture = sql_fixture("older-definition-new-version", SETUP);
    for sql in [
        "CREATE VIEW new_view AS SELECT a FROM ot x(a)",
        "CREATE MATERIALIZED PROJECTION new_projection AS SELECT a FROM ot x(a)",
        "CREATE FUNCTION new_function() RETURNS INT AS '1'",
        "CREATE PROCEDURE new_procedure() AS 'SELECT k FROM ot'",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let cassie = &fixture.cassie;

    // Act
    let view = cassie.midge.get_view("new_view").expect("view metadata");
    let projection = cassie
        .catalog
        .get_materialized_projection("new_projection")
        .and_then(|metadata| metadata.materialized);
    let function = cassie
        .midge
        .get_function("new_function")
        .expect("function metadata");
    let procedure = cassie
        .midge
        .get_procedure("new_procedure")
        .expect("procedure metadata");
    let versions = [
        serde_json::to_value(view),
        serde_json::to_value(projection),
        serde_json::to_value(function),
        serde_json::to_value(procedure),
    ]
    .map(|record| record.expect("record")["definition_semantics_version"].as_u64());

    // Assert
    assert_eq!(versions, [Some(3); 4]);
}

#[test]
fn should_start_with_an_older_view_in_the_store() {
    // Arrange
    crate::support_sql::use_local_storage();
    let directory = Directory(crate::support_sql::data_dir("older_definition_restart"));
    let cassie = Cassie::new_with_data_dir(&directory.0).expect("create the store");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in SETUP
        .iter()
        .copied()
        .chain(["CREATE VIEW v1 AS SELECT a, b FROM ot x(a, b)"])
    {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    age_view(&cassie, "v1");
    cassie.shutdown();
    drop(session);
    drop(cassie);

    // Act
    let restored = Cassie::new_with_data_dir(&directory.0).expect("reopen the store");
    restored.startup().expect("start with an older view");
    let session = restored.create_session("tester", None);
    let run = |sql: &str| restored.execute_sql(&session, sql, vec![]);
    let refused = run("SELECT * FROM v1")
        .map(|_| ())
        .map_err(|error| error.descriptor().sql_state);
    let listed = run("SELECT viewname FROM pg_views WHERE viewname = 'v1'")
        .expect("pg_views")
        .rows()
        .to_vec();
    let columns = run("SELECT column_name FROM information_schema.columns \
                       WHERE table_name = 'v1' ORDER BY column_name")
    .expect("information_schema.columns")
    .rows()
    .to_vec();
    run("DROP VIEW v1").expect("drop the older view");

    // Assert
    assert_eq!(refused, Err("0A000"));
    assert_eq!(listed, vec![vec![Value::String("v1".into())]]);
    assert_eq!(
        columns,
        vec![
            vec![Value::String("a".into())],
            vec![Value::String("b".into())],
        ]
    );
    restored.shutdown();
}
