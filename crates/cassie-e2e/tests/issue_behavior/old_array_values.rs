//! Array values in the form that an earlier version stored.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;

const TIME: &str = "2020-01-03 10:00:00+02";

/// Refs #2293.
#[test]
fn should_refuse_a_time_that_a_unique_array_already_holds_as_text() {
    // Arrange
    let fixture = sql_fixture(
        "old-array-values",
        &["CREATE TABLE t (id INT, a TIMESTAMPTZ[] UNIQUE)"],
    );
    // An earlier version stored the text of ARRAY['...'] without converting it.
    let old_row = serde_json::json!({
        "id": 1,
        "a": {"$cassie_array_v1": {
            "version": 1,
            "dimensions": [{"length": 1, "lower_bound": 1}],
            "elements": [{"String": TIME}],
        }},
    });
    let midge = &fixture.cassie.midge;
    midge
        .put_document("t", Some("old".to_owned()), old_row)
        .expect("store the old row");

    // Act
    let inserted = fixture
        .execute(&format!(
            "INSERT INTO t VALUES (2, ARRAY['{TIME}']::TIMESTAMPTZ[])"
        ))
        .map(|result| result.command().to_owned())
        .map_err(|error| error.sql_state().to_owned());

    let different_bounds = fixture.execute(&format!(
        "INSERT INTO t VALUES (3, '[0:0]={{\"{TIME}\"}}'::TIMESTAMPTZ[])"
    ));
    let other_zone =
        fixture.execute("INSERT INTO t VALUES (4, ARRAY['2020-01-03 08:00:00+00']::TIMESTAMPTZ[])");

    // Assert
    assert!(different_bounds.is_ok());
    assert_eq!(other_zone.unwrap_err().sql_state(), "23505");
    let same = format!("SELECT count(*) FROM t WHERE a = ARRAY['{TIME}']::TIMESTAMPTZ[]");
    assert_eq!(
        (inserted, fixture.rows(&same)),
        (Err("23505".to_owned()), vec![vec![Value::Int64(1)]]),
        "(INSERT, rows with the same time)"
    );
}
