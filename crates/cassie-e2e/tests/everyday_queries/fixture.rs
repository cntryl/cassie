use super::support_sql_fixture::{sql_fixture_with_config, SqlFixture};
use cassie::types::Value;

/// Rows in each seeded table.
pub const ROWS: i64 = 1_000;
/// About 1 KiB for every seeded row.
const READ_BUDGET_BYTES: usize = 1024 * 1024;
/// About 2 KiB for every seeded row. A statement holds each row it writes until it
/// commits, beside the row it was read from.
const WRITE_BUDGET_BYTES: usize = 2 * READ_BUDGET_BYTES;
/// An upsert also keeps the rows it was given, in case it has to wait for another
/// writer and start again.
const UPSERT_BUDGET_BYTES: usize = WRITE_BUDGET_BYTES + READ_BUDGET_BYTES / 2;
const SEED_ROWS: usize = 100;

fn seed(table: &str, row: impl Fn(i64) -> String) -> Vec<String> {
    let rows = (1..=ROWS).map(row).collect::<Vec<_>>();
    rows.chunks(SEED_ROWS)
        .map(|rows| format!("INSERT INTO {table} VALUES {}", rows.join(", ")))
        .collect()
}

/// `items` has eight ordinary columns. `parts` has one row for each item.
pub fn small_budget_fixture(label: &str) -> SqlFixture {
    fixture_with_budget(label, READ_BUDGET_BYTES)
}

/// [`small_budget_fixture`] for a statement that writes every row of a table.
pub fn small_write_budget_fixture(label: &str) -> SqlFixture {
    fixture_with_budget(label, WRITE_BUDGET_BYTES)
}

/// [`small_budget_fixture`] for an upsert of every row of a table.
pub fn small_upsert_budget_fixture(label: &str) -> SqlFixture {
    fixture_with_budget(label, UPSERT_BUDGET_BYTES)
}

fn fixture_with_budget(label: &str, budget_bytes: usize) -> SqlFixture {
    let mut setup = vec![
        "CREATE TABLE items (id BIGINT PRIMARY KEY, code TEXT NOT NULL, body TEXT NOT NULL, \
         grp BIGINT NOT NULL, amount BIGINT NOT NULL, price NUMERIC(12,2) NOT NULL, \
         active BOOLEAN NOT NULL, note TEXT)"
            .to_owned(),
        "CREATE TABLE parts (id TEXT PRIMARY KEY, item_id BIGINT NOT NULL, amount BIGINT NOT NULL)"
            .to_owned(),
        "CREATE TABLE sink (id BIGINT PRIMARY KEY, body TEXT, amount BIGINT)".to_owned(),
    ];
    setup.extend(seed("items", |id| {
        format!(
            "({id}, 'c{id}', 'body {id}', {}, {}, {id}.50, {}, NULL)",
            id % 10,
            ROWS - id,
            id % 2 == 0
        )
    }));
    setup.extend(seed("parts", |id| format!("('p{id}', {id}, {id})")));
    let mut config = cassie::config::CassieRuntimeConfig::from_env().expect("runtime config");
    if config.password.is_empty() {
        crate::support_sql::test_root_password().clone_into(&mut config.password);
    }
    config.limits.query_memory_budget_bytes = budget_bytes;
    let setup = setup.iter().map(String::as_str).collect::<Vec<_>>();
    sql_fixture_with_config(label, &setup, config)
}

/// The single BIGINT a query returns.
pub fn scalar(fixture: &SqlFixture, sql: &str) -> i64 {
    match fixture.rows(sql).as_slice() {
        [row] => match row.as_slice() {
            [Value::Int64(value)] => *value,
            other => panic!("expected one BIGINT from {sql}, got {other:?}"),
        },
        rows => panic!("expected one row from {sql}, got {}", rows.len()),
    }
}
