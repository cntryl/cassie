//! `CREATE TABLE AS` and `CREATE MATERIALIZED VIEW` declare the declared columns
//! of `*`, never the hidden row identity of a table without an `id` column
//! (#2347, #2160). The expected columns are those of `PostgreSQL` 18.6.

use cassie::types::{DataType, FieldSchema, Value};

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE g (a TEXT, b TEXT)",
    "INSERT INTO g VALUES ('1', '2')",
    "CREATE TABLE o (id TEXT, v TEXT)",
    "INSERT INTO o VALUES ('1', '2')",
    "CREATE VIEW v AS SELECT * FROM g",
    "CREATE MATERIALIZED VIEW m AS SELECT * FROM g",
    "CREATE MATERIALIZED VIEW listed AS SELECT a, b FROM g",
];

/// Queries and the names of their columns. Each gives the one row `1, 2`.
const QUERIES: &[(&str, [&str; 2])] = &[
    ("SELECT * FROM g", ["a", "b"]),
    ("SELECT g.* FROM g", ["a", "b"]),
    ("SELECT t.* FROM g t", ["a", "b"]),
    ("SELECT * FROM g t(c, d)", ["c", "d"]),
    ("SELECT * FROM (SELECT * FROM g) s", ["a", "b"]),
    ("WITH w AS (SELECT * FROM g) SELECT * FROM w", ["a", "b"]),
    ("SELECT DISTINCT * FROM g", ["a", "b"]),
    ("SELECT * FROM g UNION SELECT '1', '2'", ["a", "b"]),
    ("SELECT * FROM v", ["a", "b"]),
    ("SELECT * FROM o", ["id", "v"]),
    ("SELECT a AS id, b FROM g", ["id", "b"]),
];

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// The names of the columns of a relation, and its rows.
type Shape = (Vec<String>, Vec<Vec<Value>>);

/// The columns that the table `table` declares.
fn declared(fixture: &SqlFixture, table: &str) -> Vec<String> {
    fixture
        .rows(&format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_name = '{table}' ORDER BY ordinal_position"
        ))
        .iter()
        .map(|row| match row.as_slice() {
            [Value::String(name)] => name.clone(),
            other => panic!("a column name: {other:?}"),
        })
        .collect()
}

/// The columns that the materialized view `view` declares.
fn viewed(fixture: &SqlFixture, view: &str) -> Vec<String> {
    let definition = fixture
        .cassie
        .catalog
        .get_materialized_projection(view)
        .and_then(|metadata| metadata.materialized)
        .expect("materialized view");
    let fields = definition.output_schema.fields;
    fields.into_iter().map(|field| field.name).collect()
}

fn shape(fixture: &SqlFixture, relation: &str, columns: Vec<String>) -> Shape {
    let rows = fixture.rows(&format!("SELECT {} FROM {relation}", columns.join(", ")));
    (columns, rows)
}

/// The one row of the fixture under `names`.
fn copied(names: [&str; 2]) -> Shape {
    (
        names.map(str::to_owned).to_vec(),
        vec![vec![text("1"), text("2")]],
    )
}

/// Creates the table `table` and reads it.
fn table(fixture: &SqlFixture, table: &str, definition: &str) -> Result<Shape, String> {
    fixture
        .execute(&format!("CREATE TABLE {table} {definition}"))
        .map(|_| shape(fixture, table, declared(fixture, table)))
        .map_err(|error| error.to_string())
}

/// Creates the materialized view `view` and reads it.
fn view(fixture: &SqlFixture, view: &str, definition: &str) -> Result<Shape, String> {
    fixture
        .execute(&format!("CREATE MATERIALIZED VIEW {view} {definition}"))
        .map(|_| shape(fixture, view, viewed(fixture, view)))
        .map_err(|error| error.to_string())
}

#[test]
fn should_create_a_table_with_the_declared_columns_of_a_star() {
    // Arrange
    let fixture = sql_fixture("declared_columns_table", SETUP);
    let relations = [
        ("SELECT * FROM m", ["a", "b"]),
        ("SELECT * FROM listed", ["a", "b"]),
        ("TABLE g", ["a", "b"]),
    ];
    let queries = [QUERIES, relations.as_slice()].concat();

    // Act
    let actual = queries
        .iter()
        .enumerate()
        .map(|(number, (query, _))| {
            let created = table(&fixture, &format!("c{number}"), &format!("AS {query}"));
            (*query, created)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = queries
        .iter()
        .map(|(query, names)| (*query, Ok(copied(*names))))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn should_name_the_declared_columns_of_a_new_table_by_its_list() {
    // Arrange
    let fixture = sql_fixture("declared_columns_listed", SETUP);

    // Act
    let both = table(&fixture, "c1", "(p, q) AS SELECT * FROM g");
    let first = table(&fixture, "c2", "(p) AS SELECT t.* FROM g t");
    let too_many = fixture.execute("CREATE TABLE c3 (p, q, r) AS SELECT * FROM g");
    let empty = fixture.execute("CREATE TABLE c4 AS SELECT * FROM g WITH NO DATA");

    // Assert
    assert_eq!(both, Ok(copied(["p", "q"])));
    assert_eq!(first, Ok(copied(["p", "b"])));
    assert!(too_many.is_err(), "{too_many:?}");
    empty.expect("a table without rows");
    assert_eq!(declared(&fixture, "c4"), ["a", "b"]);
}

#[test]
fn should_create_a_table_from_a_prepared_star() {
    // Arrange
    let fixture = sql_fixture("declared_columns_prepared", SETUP);
    fixture
        .execute("PREPARE p (TEXT) AS SELECT * FROM g WHERE a = $1")
        .expect("prepare");

    // Act
    let plain = table(&fixture, "c1", "AS EXECUTE p('1')");
    let listed = table(&fixture, "c2", "(m, n) AS EXECUTE p('1')");

    // Assert
    assert_eq!(plain, Ok(copied(["a", "b"])));
    assert_eq!(listed, Ok(copied(["m", "n"])));
}

#[test]
fn should_create_a_materialized_view_with_the_declared_columns_of_a_star() {
    // Arrange
    let fixture = sql_fixture("declared_columns_view", SETUP);

    // Act
    let actual = QUERIES
        .iter()
        .enumerate()
        .map(|(number, (query, _))| {
            let created = view(&fixture, &format!("w{number}"), &format!("AS {query}"));
            (*query, created)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = QUERIES
        .iter()
        .map(|(query, names)| (*query, Ok(copied(*names))))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn should_refresh_a_materialized_view_whose_list_names_an_id() {
    // Arrange
    let fixture = sql_fixture("declared_columns_named_id", SETUP);
    let created = view(&fixture, "w", "(id, n) AS SELECT * FROM g");

    // Act
    fixture
        .execute("INSERT INTO g VALUES ('3', '4')")
        .expect("another row");
    fixture
        .execute("REFRESH MATERIALIZED VIEW w")
        .expect("refresh");
    fixture
        .execute("INSERT INTO o SELECT * FROM w WHERE id = '3'")
        .expect("copy a row of the view");

    // Assert
    assert_eq!(created, Ok(copied(["id", "n"])));
    assert_eq!(
        fixture.rows("SELECT id, n FROM w ORDER BY id"),
        [[text("1"), text("2")], [text("3"), text("4")]]
    );
    assert_eq!(
        fixture.rows("SELECT id, v FROM o ORDER BY id"),
        [[text("1"), text("2")], [text("3"), text("4")]]
    );
}

/// Rewrites the record of the materialized view `m` as an earlier version wrote
/// it: `*` declared the row identity as `id`.
fn age(fixture: &SqlFixture) {
    let mut metadata = fixture
        .cassie
        .catalog
        .get_materialized_projection("m")
        .expect("materialized view");
    let definition = metadata.materialized.as_mut().expect("definition");
    definition.options.remove("cassie.declared_stars");
    // Old definitions retained the original wildcard. New ones persist its
    // expanded columns, so the old output schema alone cannot model a star.
    "SELECT * FROM g".clone_into(&mut definition.query);
    let fields = &mut definition.output_schema.fields;
    fields.retain(|field| field.name != "id");
    fields.insert(
        0,
        FieldSchema {
            name: "id".to_owned(),
            data_type: DataType::Text,
            nullable: true,
        },
    );
    fixture
        .cassie
        .midge
        .put_projection_metadata(&metadata)
        .expect("store an earlier materialized view");
    fixture
        .cassie
        .catalog
        .register_projection_metadata(metadata);
    fixture
        .execute("REFRESH MATERIALIZED VIEW m")
        .expect("refresh an earlier materialized view");
}

#[test]
fn should_respect_explicit_columns_in_insert_sources_with_historical_views() {
    // Arrange
    let fixture = sql_fixture("declared_columns_older_source_identity", SETUP);
    age(&fixture);
    fixture
        .execute("CREATE TABLE copied (id TEXT, a TEXT, b TEXT)")
        .expect("target");

    // Act
    fixture
        .execute("INSERT INTO copied SELECT id, a, b FROM m")
        .expect("explicit columns");
    fixture
        .execute(
            "WITH m AS (SELECT 'cte' AS id, '3' AS a, '4' AS b) INSERT INTO copied SELECT * FROM m",
        )
        .expect("CTE shadows view");

    // Assert
    let rows = fixture.rows("SELECT id, a, b FROM copied ORDER BY a");
    assert_eq!(rows[0], fixture.rows("SELECT id, a, b FROM m")[0]);
    assert_eq!(rows[1], [text("cte"), text("3"), text("4")]);
}

#[test]
fn should_keep_the_columns_of_an_earlier_materialized_view() {
    // Arrange
    let fixture = sql_fixture("declared_columns_earlier", SETUP);
    age(&fixture);

    // Act
    let columns = viewed(&fixture, "m");
    let read = fixture.rows("SELECT id, a, b FROM m");
    fixture
        .execute("INSERT INTO o SELECT * FROM m")
        .expect("copy the declared columns");
    fixture
        .execute("ALTER TABLE g ADD COLUMN c TEXT")
        .expect("add a column");
    let wider = fixture.execute("REFRESH MATERIALIZED VIEW m");

    // Assert
    assert_eq!(columns, ["id", "a", "b"]);
    assert_eq!(read, fixture.rows("SELECT id, a, b FROM g"));
    assert_eq!(
        fixture.rows("SELECT id, v FROM o"),
        [[text("1"), text("2")], [text("1"), text("2")]]
    );
    assert!(
        wider.is_err(),
        "the rows have one more column than the view: {wider:?}"
    );
    assert_eq!(viewed(&fixture, "m"), ["id", "a", "b"]);
    assert_eq!(fixture.rows("SELECT id, a, b FROM m"), read);
}
