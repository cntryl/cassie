//! A `WITH` query that runs once passes its rows on with the types of its
//! columns, so a calculation with a date or a comparison of an enum gives what
//! it gives for a table (#2131). The values are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// A type, a value of it, a calculation that needs the type, and the texts
/// PostgreSQL gives for the calculation and for the value.
struct Kind {
    name: &'static str,
    value: &'static str,
    calculation: &'static str,
    result: &'static str,
    text: &'static str,
}

const fn kind(
    name: &'static str,
    value: &'static str,
    calculation: &'static str,
    result: &'static str,
    text: &'static str,
) -> Kind {
    Kind {
        name,
        value,
        calculation,
        result,
        text,
    }
}

const KINDS: [Kind; 24] = [
    kind(
        "DATE",
        "'2020-01-02'",
        "a.x + 7",
        "2020-01-09",
        "2020-01-02",
    ),
    kind(
        "TIMESTAMP",
        "'2020-01-02 03:04:05.5'",
        "a.x + INTERVAL '1 day'",
        "2020-01-03 03:04:05.5",
        "2020-01-02 03:04:05.5",
    ),
    kind(
        "TIMESTAMPTZ",
        "'2020-01-02 03:04:05.5+02'",
        "a.x + INTERVAL '1 day'",
        "2020-01-03 01:04:05.5+00",
        "2020-01-02 01:04:05.5+00",
    ),
    kind(
        "TIME",
        "'03:04:05.5'",
        "a.x + INTERVAL '1 hour'",
        "04:04:05.5",
        "03:04:05.5",
    ),
    kind(
        "TIMETZ",
        "'03:04:05.5+02'",
        "a.x + INTERVAL '1 hour'",
        "04:04:05.5+02",
        "03:04:05.5+02",
    ),
    kind(
        "INTERVAL",
        "'1 day 02:00:00'",
        "a.x * 2",
        "2 days 04:00:00",
        "1 day 02:00:00",
    ),
    kind("CHAR(5)", "'ab'", "a.x = 'ab'", "true", "ab"),
    kind("VARCHAR(5)", "'ab'", "a.x || '!'", "ab!", "ab"),
    kind("BOOLEAN", "TRUE", "NOT a.x", "false", "true"),
    kind("JSONB", "'{\"a\": 1}'", "a.x -> 'a'", "1", "{\"a\": 1}"),
    kind(
        "UUID",
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
        "a.x = 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
        "true",
        "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
    ),
    kind(
        "INET",
        "'10.0.0.1/24'",
        "host(a.x)",
        "10.0.0.1",
        "10.0.0.1/24",
    ),
    kind(
        "BYTEA",
        "'\\x0102'",
        "encode(a.x, 'hex')",
        "0102",
        "\\x0102",
    ),
    kind("BIT(3)", "B'101'", "a.x = B'101'", "true", "101"),
    kind("REAL", "1.5", "a.x * 2", "3", "1.5"),
    kind("SMALLINT", "1", "a.x + 1", "2", "1"),
    kind("NUMERIC(6, 2)", "1.5", "a.x + 1", "2.50", "1.50"),
    kind("mood", "'ok'", "a.x > 'sad'", "true", "ok"),
    kind("day", "'2020-01-02'", "a.x + 7", "2020-01-09", "2020-01-02"),
    kind("pair", "ROW(1, 'b')", "(a.x).n + 1", "2", "(1,b)"),
    kind("INT[]", "'{1,2}'", "a.x[2] + 1", "3", "{1,2}"),
    kind(
        "DATE[]",
        "'{2020-01-02}'",
        "a.x[1] + 7",
        "2020-01-09",
        "{2020-01-02}",
    ),
    kind(
        "CHAR(3)[]",
        "'{a,bb}'",
        "array_position(a.x, 'bb')",
        "2",
        "{\"a  \",\"bb \"}",
    ),
    kind("mood[]", "'{sad,ok}'", "a.x[2] > 'sad'", "true", "{sad,ok}"),
];

const TYPES: [&str; 3] = [
    "CREATE TYPE mood AS ENUM ('sad', 'ok')",
    "CREATE DOMAIN day AS DATE",
    "CREATE TYPE pair AS (n INT, s TEXT)",
];

/// Every place of a write that reads the rows. Each returns one row with the
/// calculation as text.
const READERS: [&str; 7] = [
    "INSERT INTO notes SELECT 2, <calculation> FROM a RETURNING note",
    "INSERT INTO notes VALUES (3, (SELECT <calculation> FROM a)) RETURNING note",
    "UPDATE notes SET note = <calculation> FROM a WHERE id = 1 RETURNING note",
    "UPDATE notes SET note = (SELECT <calculation> FROM a) WHERE id = 1 RETURNING note",
    "MERGE INTO notes USING a ON notes.id = 1 \
     WHEN MATCHED THEN UPDATE SET note = <calculation> RETURNING note",
    "INSERT INTO notes VALUES (1, 'new') ON CONFLICT (id) \
     DO UPDATE SET note = (SELECT <calculation> FROM a) RETURNING note",
    "DELETE FROM notes WHERE id = 1 RETURNING (SELECT <calculation> FROM a)",
];

/// Two readers of a volatile query, so that it cannot be copied.
const VOLATILE: &str = "WITH a AS (SELECT <value>::<type> AS x, random() AS r), \
     z AS (INSERT INTO seen SELECT 1 FROM a RETURNING n)";
const DATA_CHANGING: &str = "WITH a AS (INSERT INTO source VALUES (<value>) RETURNING x)";

/// A statement and its only returned value.
type Outcome = (String, Result<Vec<Vec<Value>>, String>);

fn fixture(kind: &Kind) -> SqlFixture {
    let source = format!("CREATE TABLE source (x {})", kind.name);
    let kept = format!("CREATE TABLE kept (id INT PRIMARY KEY, x {})", kind.name);
    let mut setup = TYPES.to_vec();
    setup.extend([
        "CREATE TABLE seen (n INT)",
        "CREATE TABLE notes (id INT PRIMARY KEY, note TEXT)",
        "INSERT INTO notes VALUES (1, 'old')",
        source.as_str(),
        kept.as_str(),
    ]);
    sql_fixture("with-column-types", &setup)
}

fn run(fixture: &SqlFixture, sql: String) -> Outcome {
    let returned = fixture
        .execute(&sql)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string());
    (sql, returned)
}

fn with(kind: &Kind, value: &str, query: &str, reader: &str) -> String {
    format!("{query} {reader}")
        .replace("<value>", value)
        .replace("<type>", kind.name)
        .replace("<calculation>", &format!("({})::text", kind.calculation))
}

/// Runs every reader of `query` for every type, with `value` in place of the
/// value of the type if there is one.
fn calculations(query: &str, value: Option<&str>) -> Vec<Outcome> {
    KINDS
        .iter()
        .flat_map(|kind| {
            let fixture = fixture(kind);
            READERS.map(|reader| {
                let sql = with(kind, value.unwrap_or(kind.value), query, reader);
                run(&fixture, sql)
            })
        })
        .collect()
}

fn expect(actual: &[Outcome], expected: impl Fn(&Kind) -> Value) -> Vec<Outcome> {
    actual
        .iter()
        .zip(KINDS.iter().flat_map(|kind| READERS.map(|_| kind)))
        .map(|((sql, _), kind)| (sql.clone(), Ok(vec![vec![expected(kind)]])))
        .collect()
}

#[test]
fn should_calculate_with_the_column_types_of_a_volatile_with_query() {
    // Arrange
    let query = VOLATILE;

    // Act
    let actual = calculations(query, None);

    // Assert
    let expected = expect(&actual, |kind| Value::String(kind.result.into()));
    assert_eq!(actual, expected);
}

#[test]
fn should_calculate_with_the_column_types_of_a_data_changing_with_query() {
    // Arrange
    let query = DATA_CHANGING;

    // Act
    let actual = calculations(query, None);

    // Assert
    let expected = expect(&actual, |kind| Value::String(kind.result.into()));
    assert_eq!(actual, expected);
}

#[test]
fn should_calculate_with_a_null_of_every_column_type_of_a_with_query() {
    // Arrange
    let queries = [VOLATILE, DATA_CHANGING];

    // Act
    let actual = queries.map(|query| calculations(query, Some("NULL")));

    // Assert
    let expected = [&actual[0], &actual[1]].map(|outcomes| expect(outcomes, |_| Value::Null));
    assert_eq!(actual, expected);
}

#[test]
fn should_calculate_with_the_column_types_of_a_with_query_without_rows() {
    // Arrange
    let queries = [
        "WITH a AS (SELECT <value>::<type> AS x, random() AS r WHERE FALSE), \
         z AS (INSERT INTO seen SELECT 1 FROM a RETURNING n)",
        "WITH a AS (DELETE FROM source WHERE FALSE RETURNING x)",
    ];
    let reader = "INSERT INTO notes VALUES (4, (SELECT <calculation> FROM a)) RETURNING note";

    // Act
    let actual = queries.map(|query| {
        KINDS
            .iter()
            .map(|kind| run(&fixture(kind), with(kind, kind.value, query, reader)))
            .collect::<Vec<Outcome>>()
    });

    // Assert
    let expected = queries.map(|query| {
        KINDS
            .iter()
            .map(|kind| {
                let sql = with(kind, kind.value, query, reader);
                (sql, Ok(vec![vec![Value::Null]]))
            })
            .collect::<Vec<Outcome>>()
    });
    assert_eq!(actual, expected);
}

#[test]
fn should_calculate_with_every_row_that_a_with_query_passes_on() {
    // Arrange
    let query = "WITH a AS (INSERT INTO source VALUES (<value>), (NULL), (<value>) RETURNING x)";
    let reader = "INSERT INTO notes \
         SELECT 5, count(*) || ' ' || count(a.x) || ' ' || min(<calculation>) FROM a RETURNING note";

    // Act
    let actual = KINDS
        .iter()
        .map(|kind| run(&fixture(kind), with(kind, kind.value, query, reader)))
        .collect::<Vec<Outcome>>();

    // Assert
    let expected = KINDS
        .iter()
        .map(|kind| {
            let sql = with(kind, kind.value, query, reader);
            let note = format!("3 2 {}", kind.result);
            (sql, Ok(vec![vec![Value::String(note)]]))
        })
        .collect::<Vec<Outcome>>();
    assert_eq!(actual, expected);
}

#[test]
fn should_store_a_value_of_every_type_that_a_with_query_passes_on() {
    // Arrange
    let queries = [VOLATILE, DATA_CHANGING];
    let reader = "INSERT INTO kept SELECT 1, a.x FROM a RETURNING x::text";

    // Act
    let actual = queries.map(|query| {
        KINDS
            .iter()
            .map(|kind| run(&fixture(kind), with(kind, kind.value, query, reader)))
            .collect::<Vec<Outcome>>()
    });

    // Assert
    let expected = queries.map(|query| {
        KINDS
            .iter()
            .map(|kind| {
                let sql = with(kind, kind.value, query, reader);
                (sql, Ok(vec![vec![Value::String(kind.text.into())]]))
            })
            .collect::<Vec<Outcome>>()
    });
    assert_eq!(actual, expected);
}

#[test]
fn should_read_the_rows_of_a_data_changing_with_query_by_their_types() {
    // Arrange
    let reader = "SELECT <calculation> FROM a";

    // Act
    let actual = KINDS
        .iter()
        .map(|kind| {
            run(
                &fixture(kind),
                with(kind, kind.value, DATA_CHANGING, reader),
            )
        })
        .collect::<Vec<Outcome>>();

    // Assert
    let expected = KINDS
        .iter()
        .map(|kind| {
            let sql = with(kind, kind.value, DATA_CHANGING, reader);
            (sql, Ok(vec![vec![Value::String(kind.result.into())]]))
        })
        .collect::<Vec<Outcome>>();
    assert_eq!(actual, expected);
}
