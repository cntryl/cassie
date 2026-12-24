//! A time range limits what a time-series index reads, also when the query
//! names no partition, and an index read that does not fit in the query memory
//! leaves the query to the rows (#2035).

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::extended::ExtendedType;
use cassie::types::Value;

use super::support_sql as support;

/// Rows per table, fifteen minutes apart, so that an hour bucket holds four.
const ROWS: usize = 48;

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

fn timestamp(row: usize, zone: &str) -> String {
    let (day, hour, minute) = (1 + row / 96, row / 4 % 24, row % 4 * 15);
    format!("2026-01-{day:02} {hour:02}:{minute:02}:00{zone}")
}

/// A table of `rows` events. With index options it gets a time-series index.
fn seed(
    cassie: &Cassie,
    session: &CassieSession,
    table: &str,
    column_type: &str,
    rows: usize,
    index: Option<&str>,
) {
    let zone = if column_type == "TIMESTAMPTZ" {
        "+00"
    } else {
        ""
    };
    run(
        cassie,
        session,
        &format!("CREATE TABLE {table} (device TEXT, v INT, at {column_type})"),
    );
    for start in (0..rows).step_by(ROWS) {
        let values = (start..rows.min(start + ROWS))
            .map(|row| format!("('d{}', {row}, '{}')", row % 3, timestamp(row, zone)))
            .collect::<Vec<_>>()
            .join(", ");
        run(
            cassie,
            session,
            &format!("INSERT INTO {table} VALUES {values}"),
        );
    }
    if let Some(options) = index {
        run(
            cassie,
            session,
            &format!("CREATE INDEX {table}_at ON {table} USING time_series (at) {options}"),
        );
    }
}

fn entries_scanned(cassie: &Cassie) -> u64 {
    cassie.metrics()["time_series"]["index_entries_scanned"]
        .as_u64()
        .expect("time-series counter")
}

fn values(cassie: &Cassie, session: &CassieSession, sql: &str, params: &[Value]) -> Vec<i64> {
    cassie
        .execute_sql(session, sql, params.to_vec())
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .iter()
        .map(|row| match row.first() {
            Some(Value::Int64(value)) => *value,
            other => panic!("expected a value, got {other:?}"),
        })
        .collect()
}

/// Typed parameters, as a client that declares their type binds them.
fn typed(kind: ExtendedType, texts: [&str; 2]) -> [Value; 2] {
    texts.map(|text| Value::Typed(kind.parse_text(text).expect("a timestamp")))
}

/// The values `indexed` returns for `filter`, which `plain` returns as well,
/// and the index entries read for them.
fn indexed_read(
    cassie: &Cassie,
    session: &CassieSession,
    filter: &str,
    params: &[Value],
) -> (Vec<i64>, u64) {
    let sql = |table: &str| format!("SELECT v FROM {table} WHERE {filter} ORDER BY v");
    let expected = values(cassie, session, &sql("plain"), params);
    let before = entries_scanned(cassie);
    let rows = values(cassie, session, &sql("indexed"), params);
    assert_eq!(rows, expected, "{filter}");
    (rows, entries_scanned(cassie) - before)
}

#[test]
fn should_read_one_bucket_of_an_index_without_partitions() {
    let kinds = [
        ("TIMESTAMP", "", ExtendedType::Timestamp { precision: None }),
        (
            "TIMESTAMPTZ",
            "+00",
            ExtendedType::TimestampTz { precision: None },
        ),
    ];
    for (column_type, zone, kind) in kinds {
        // Arrange
        let cassie = support::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        let index = Some("WITH (bucket_width = '1 hour')");
        seed(&cassie, &session, "indexed", column_type, ROWS, index);
        seed(&cassie, &session, "plain", column_type, ROWS, None);
        let start = format!("2026-01-01 01:00:00{zone}");
        let end = format!("2026-01-01 02:00:00{zone}");
        let last = format!("2026-01-01 01:45:00{zone}");
        let params = typed(kind, [&start, &end]);

        // Act
        let literals = indexed_read(
            &cassie,
            &session,
            &format!("at >= '{start}' AND at < '{end}'"),
            &[],
        );
        let between = indexed_read(
            &cassie,
            &session,
            &format!("at BETWEEN '{start}' AND '{last}'"),
            &[],
        );
        let bound = indexed_read(&cassie, &session, "at >= $1 AND at < $2", &params);
        let reversed = indexed_read(
            &cassie,
            &session,
            &format!("at >= '{end}' AND at < '{start}'"),
            &[],
        );

        // Assert
        let bucket = (vec![4, 5, 6, 7], 4);
        assert_eq!(literals, bucket, "{column_type}");
        assert_eq!(between, bucket, "{column_type}");
        assert_eq!(bound, bucket, "{column_type}");
        assert_eq!(reversed, (Vec::new(), 0), "{column_type}");
    }
}

#[test]
fn should_bound_the_read_by_text_parameters() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let index = Some("WITH (bucket_width = '1 hour')");
    seed(&cassie, &session, "indexed", "TIMESTAMP", ROWS, index);
    seed(&cassie, &session, "plain", "TIMESTAMP", ROWS, None);
    let params =
        ["2026-01-01 01:00:00", "2026-01-01 02:00:00"].map(|text| Value::String(text.to_owned()));

    // Act
    let read = indexed_read(&cassie, &session, "at >= $1 AND at < $2", &params);

    // Assert
    assert_eq!(read, (vec![4, 5, 6, 7], 4));
}

#[test]
fn should_read_each_unnamed_partition_within_the_bounds() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let index = Some("WITH (bucket_width = '1 hour', partition_by = device)");
    seed(&cassie, &session, "indexed", "TIMESTAMP", ROWS, index);
    seed(&cassie, &session, "plain", "TIMESTAMP", ROWS, None);
    let hour = "at >= '2026-01-01 01:00:00' AND at < '2026-01-01 02:00:00'";

    // Act
    let unnamed = indexed_read(&cassie, &session, hour, &[]);
    let named = indexed_read(&cassie, &session, &format!("device = 'd1' AND {hour}"), &[]);
    let open = indexed_read(&cassie, &session, "at >= '2026-01-01 11:00:00'", &[]);

    // Assert
    assert_eq!(unnamed, (vec![4, 5, 6, 7], 4));
    assert_eq!(named, (vec![4, 7], 2));
    assert_eq!(open, (vec![44, 45, 46, 47], 4));
}

#[test]
fn should_answer_from_the_rows_when_the_index_read_exceeds_its_memory() {
    // Arrange
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("runtime config"));
    config.limits.query_memory_budget_bytes = 256 * 1024;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let index = Some("WITH (bucket_width = '1 day')");
    seed(&cassie, &session, "indexed", "TIMESTAMP", 2_000, index);
    let sql = "SELECT v FROM indexed WHERE at >= '2026-01-01 00:00:00' LIMIT 1";

    // Act
    let rows = values(&cassie, &session, sql, &[]);

    // Assert
    assert_eq!(rows.len(), 1);
    assert_eq!(cassie.metrics()["time_series"]["bucket_native_hits"], 0);
}
