//! `concat`, `concat_ws`, `format` and `||` write a value as `PostgreSQL` does
//! (#2080).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const INSTANT: &str = "TIMESTAMPTZ '2026-01-01 02:00:00+00'";

fn values_table(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "SET TIME ZONE 'America/New_York'",
            "CREATE TABLE written (flag BOOLEAN, at TIMESTAMPTZ, local_at TIMESTAMP, day DATE, \
             price NUMERIC(10,2), ratio DOUBLE PRECISION, small REAL, code UUID, span INTERVAL, \
             label NAME, doc JSONB, amount INT, note TEXT)",
            "INSERT INTO written VALUES (true, '2026-01-01 02:00:00+00', '2026-01-01 02:00:00', \
             '2026-01-01', 1.50, 1e20, 1.25, '550e8400-e29b-41d4-a716-446655440000', \
             '1 year 2 days', 'owner', '{\"b\": [1,2], \"a\": null}', 7, 'x y')",
        ],
    )
}

fn texts(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .remove(0)
        .into_iter()
        .map(|value| match value {
            Value::String(text) => text,
            Value::Null => "NULL".to_owned(),
            other => panic!("not text: {other:?} from {sql}"),
        })
        .collect()
}

#[test]
fn should_write_a_boolean_as_t_through_the_text_functions() {
    // Arrange
    let fixture = values_table("issue-2080-boolean");
    let sql = "SELECT concat(true), concat_ws(',', true, false), format('%s', flag), \
               format('%L', flag), concat(flag), quote_nullable(flag), ''::text || flag FROM written";

    // Act
    let written = texts(&fixture, sql);

    // Assert
    assert_eq!(written, ["t", "t,f", "t", "'t'", "t", "'true'", "true"]);
}

#[test]
fn should_write_jsonb_with_the_spacing_of_postgresql() {
    // Arrange
    let fixture = values_table("issue-2080-jsonb");
    let sql = "SELECT concat(doc), format('%s', doc), concat_ws(',', doc), ''::text || doc, \
               concat('{\"a\":1}'::jsonb) FROM written";
    let stored = "{\"a\": null, \"b\": [1, 2]}";

    // Act
    let written = texts(&fixture, sql);

    // Assert
    assert_eq!(written, [stored, stored, stored, stored, "{\"a\": 1}"]);
}

#[test]
fn should_write_a_timestamptz_in_the_session_time_zone() {
    // Arrange
    let fixture = values_table("issue-2080-timestamptz");
    let sql = format!(
        "SELECT concat(at), format('%s', at), concat_ws(',', at), ''::text || at, \
         concat({INSTANT}), concat(ARRAY[{INSTANT}]) FROM written"
    );
    let local = "2025-12-31 21:00:00-05";

    // Act
    let written = texts(&fixture, &sql);

    // Assert
    assert_eq!(
        written,
        [
            local,
            local,
            local,
            local,
            local,
            "{\"2025-12-31 21:00:00-05\"}"
        ]
    );
}

#[test]
fn should_join_numbers_with_concat_ws() {
    // Arrange
    let fixture = values_table("issue-2080-concat-ws");
    let sql = "SELECT concat_ws('-', 7, 'x'), concat_ws(',', price, amount, NULL), \
               concat_ws('-', NULL, NULL) FROM written";

    // Act
    let written = texts(&fixture, sql);
    let rejected = fixture.execute("SELECT concat_ws(7, 'a', 'b')");

    // Assert
    assert_eq!(written, ["7-x", "1.50,7", ""]);
    assert!(rejected.is_err(), "the separator is text");
}

#[test]
fn should_write_a_float_as_postgresql_does() {
    // Arrange
    let fixture = values_table("issue-2080-float");
    let sql = "SELECT concat(ratio), ''::text || ratio, format('%s', 1.5e-7::float8), \
               concat('NaN'::float8) FROM written";

    // Act
    let written = texts(&fixture, sql);

    // Assert
    assert_eq!(written, ["100000000000000000000", "100000000000000000000", "1.5e-07", "NaN"]);
}

#[test]
fn should_write_each_type_as_the_concatenation_operator_does() {
    // Arrange
    let fixture = values_table("issue-2080-pipe");
    let columns = [
        "at", "local_at", "day", "price", "ratio", "small", "code", "span", "label", "doc",
        "amount", "note",
    ];
    let comparisons = columns
        .map(|column| format!("concat({column}) = ''::text || {column}"))
        .join(", ");

    // Act
    let equal = fixture
        .rows(&format!("SELECT {comparisons} FROM written"))
        .remove(0);

    // Assert
    assert_eq!(equal, vec![Value::Bool(true); columns.len()]);
}

#[test]
fn should_write_a_bound_parameter_like_a_literal() {
    // Arrange
    let fixture = values_table("issue-2080-parameters");

    // Act
    let written = fixture
        .cassie
        .execute_sql(
            &fixture.session,
            "SELECT concat($1::boolean, '|', $2::float8, '|', $3::timestamptz)",
            vec![
                Value::Bool(true),
                Value::Float64(1e20),
                Value::String("2026-01-01 02:00:00+00".to_owned()),
            ],
        )
        .expect("concat of bound parameters")
        .rows()
        .to_vec();

    // Assert
    assert_eq!(
        written,
        [[Value::String("t|100000000000000000000|2025-12-31 21:00:00-05".to_owned())]]
    );
}
