//! Indexes whose keys or condition are computed by an expression.

mod altered;
mod cases;
mod coverage;
mod sessions;
mod upgrade;
mod values;

use super::support_sql_fixture::SqlFixture;
use cassie::types::Value;

/// The ids that `sql` returns, or the SQLSTATE it fails with.
fn ids(fixture: &SqlFixture, sql: &str) -> Result<Vec<i64>, String> {
    let result = fixture
        .execute(sql)
        .map_err(|error| format!("{}: {error}", error.sql_state()))?;
    Ok(result
        .rows()
        .iter()
        .map(|row| match row[0] {
            Value::Int64(id) => id,
            ref other => panic!("{sql} returned {other:?} for an id"),
        })
        .collect())
}

/// `"ok"`, or the SQLSTATE that `sql` fails with.
fn outcome(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

fn plan(fixture: &SqlFixture, sql: &str) -> String {
    match &fixture.rows(&format!("EXPLAIN {sql}"))[0][0] {
        Value::String(plan) => plan.clone(),
        other => panic!("EXPLAIN returned {other:?}"),
    }
}
