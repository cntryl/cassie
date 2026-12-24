//! Indexes whose keys or condition are computed by an expression.

/// The case of each variant of an enum. A new variant does not compile until it
/// is listed with a case, or as one that has none.
macro_rules! case_of_each {
    ($kind:ty, none: [$($none:pat),*], $($variant:pat => $case:literal,)+) => {{
        let _ = |value: &$kind| match value {
            $($none)|* | $($variant)|+ => (),
        };
        [$($case),+]
    }};
}

mod altered;
mod cases;
mod coverage;
mod failed;
mod retyped;
mod revised_values;
mod sessions;
mod upgrade;
mod values;

use super::support_sql_fixture::SqlFixture;
use cassie::app::Cassie;
use cassie::types::Value;
use cassie_storage::adapter::Midge;
use cassie_storage::key_codec::encode_u64_component;
use cassie_test_support::support_sql::{canonical_test_collection, canonical_test_index};

/// What the keys of the entries of `index` of `table` start with.
fn entry_prefix(cassie: &Cassie, table: &str, index: &str) -> Vec<u8> {
    let table = canonical_test_collection(cassie, table);
    let relation = cassie
        .midge
        .collection_metadata(&table)
        .expect("read the table")
        .expect("a stored table")
        .storage_id;
    // The catalog has no id for an index that was just created.
    let id = cassie
        .midge
        .get_index(&table, &canonical_test_index(cassie, &table, index))
        .expect("read the index")
        .expect("a stored index")
        .storage_id()
        .expect("an index with an id");
    let mut prefix = Midge::scalar_index_collection_prefix_for_diagnostics(relation);
    prefix.extend(encode_u64_component(id));
    prefix
}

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
