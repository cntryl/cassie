//! A time range limits what a time-series index reads, also when the query
//! names no partition, and an index read that does not fit in the query memory
//! leaves the query to the rows (#2035). An index that is not in use does so
//! too, and the rows are then filtered one at a time.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::extended::ExtendedType;
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use serde_json::{json, Value as JsonValue};

use super::support_sql as support;
use super::support_sql_script::{sql, Database};

/// Rows per table, fifteen minutes apart, so that an hour bucket holds four.
const ROWS: usize = 48;

/// Rows that do not fit in [`SMALL_BUDGET`] at once.
const MANY_ROWS: usize = 2_000;
const SMALL_BUDGET: usize = 256 * 1024;

/// Ranges that match many rows and keep few, with the values that
/// PostgreSQL 18.6 returns for them from [`MANY_ROWS`] rows.
const FEW_OF_MANY: [(&str, &[i64]); 2] = [
    (
        "at >= '2026-01-10 00:00:00' ORDER BY v LIMIT 3",
        &[864, 865, 866],
    ),
    (
        "at >= '2026-01-02 00:00:00' AND device = 'd1' ORDER BY v DESC LIMIT 2 OFFSET 1",
        &[1996, 1993],
    ),
];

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
        &format!("CREATE TABLE {table} (device TEXT, v BIGINT, at {column_type})"),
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

fn counter(cassie: &Cassie, name: &str) -> u64 {
    cassie.metrics()["time_series"][name]
        .as_u64()
        .expect("time-series counter")
}

fn entries_scanned(cassie: &Cassie) -> u64 {
    counter(cassie, "index_entries_scanned")
}

/// `indexed` with [`MANY_ROWS`] rows, an index and [`SMALL_BUDGET`].
fn small_budget_fixture() -> (Cassie, CassieSession) {
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("runtime config"));
    config.limits.query_memory_budget_bytes = SMALL_BUDGET;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let index = Some("WITH (bucket_width = '1 day')");
    seed(&cassie, &session, "indexed", "TIMESTAMP", MANY_ROWS, index);
    (cassie, session)
}

/// Marks the index of `indexed` the way startup marks one that it cannot
/// repair: with a generation that no table reaches.
fn leave_index_unused(cassie: &Cassie) {
    let collection = cassie
        .catalog
        .get_schema("indexed")
        .expect("table")
        .collection;
    let index = cassie
        .catalog
        .get_index(&collection, "indexed_at")
        .expect("index")
        .name;
    let key = cassie
        .midge
        .time_series_manifest_key_for_diagnostics(&collection, &index)
        .expect("manifest key");
    let raw = cassie
        .midge
        .raw_get(StorageFamily::Data, &key)
        .expect("read manifest")
        .expect("manifest");
    let mut manifest: JsonValue = serde_json::from_slice(&raw).expect("manifest JSON");
    manifest["generation"] = json!(u64::MAX);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &key,
            &serde_json::to_vec(&manifest).expect("encode manifest"),
        )
        .expect("retire the index");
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
    let (cassie, session) = small_budget_fixture();
    let sql = "SELECT v FROM indexed WHERE at >= '2026-01-01 00:00:00' LIMIT 1";

    // Act
    let rows = values(&cassie, &session, sql, &[]);

    // Assert
    assert_eq!(rows.len(), 1);
    assert_eq!(counter(&cassie, "bucket_native_hits"), 0);
}

#[test]
fn should_keep_few_rows_of_a_range_whose_index_read_exceeds_its_memory() {
    // Arrange
    let (cassie, session) = small_budget_fixture();

    // Act
    let answers = FEW_OF_MANY.map(|(rest, _)| {
        let sql = format!("SELECT v FROM indexed WHERE {rest}");
        values(&cassie, &session, &sql, &[])
    });

    // Assert
    assert_eq!(answers, FEW_OF_MANY.map(|(_, expected)| expected.to_vec()));
    assert_eq!(counter(&cassie, "bucket_native_hits"), 0);
}

#[test]
fn should_filter_the_rows_one_at_a_time_while_the_index_is_unused() {
    // Arrange
    let (cassie, session) = small_budget_fixture();
    leave_index_unused(&cassie);
    let half_hour =
        "SELECT v FROM indexed WHERE at >= '2026-01-10 00:00:00' AND at < '2026-01-10 00:30:00' \
         ORDER BY v";

    // Act
    let few_of_many = FEW_OF_MANY.map(|(rest, _)| {
        let sql = format!("SELECT v FROM indexed WHERE {rest}");
        values(&cassie, &session, &sql, &[])
    });
    let few_matches = values(&cassie, &session, half_hour, &[]);

    // Assert
    assert_eq!(
        few_of_many,
        FEW_OF_MANY.map(|(_, expected)| expected.to_vec())
    );
    assert_eq!(few_matches, vec![864, 865]);
    assert_eq!(counter(&cassie, "bucket_native_hits"), 0);
    assert_eq!(counter(&cassie, "fallback_scans"), 3);
    assert_eq!(
        cassie.metrics()["time_series"]["last_fallback_reason"],
        "stale-bucket-metadata"
    );
}

/// Refs #1350
#[test]
fn should_read_one_partition_given_a_declared_parameter() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let index = Some("WITH (bucket_width = '1 hour', partition_by = device)");
    seed(&cassie, &session, "indexed", "TIMESTAMP", ROWS, index);
    let hour = "at >= '2026-01-01 01:00:00' AND at < '2026-01-01 02:00:00'";
    for (name, types) in [("declared", "(TEXT)"), ("inferred", "")] {
        run(
            &cassie,
            &session,
            &format!(
                "PREPARE {name} {types} AS SELECT v FROM indexed \
                 WHERE device = $1 AND {hour} ORDER BY v"
            ),
        );
    }

    // Act
    let reads = ["EXECUTE declared('d1')", "EXECUTE inferred('d1')"].map(|sql| {
        let before = entries_scanned(&cassie);
        let rows = values(&cassie, &session, sql, &[]);
        (rows, entries_scanned(&cassie) - before)
    });

    // Assert
    assert_eq!(reads, [(vec![4, 7], 2), (vec![4, 7], 2)]);
}

/// Refs #1350
#[test]
fn should_read_one_integer_partition_given_a_declared_parameter() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE numbered (device INT, v BIGINT, at TIMESTAMP)",
        "INSERT INTO numbered VALUES (1, 1, '2026-01-01 01:00:00'), \
         (2, 2, '2026-01-01 01:15:00'), (-3, 3, '2026-01-01 01:30:00')",
        "CREATE INDEX numbered_at ON numbered USING time_series (at) \
         WITH (bucket_width = '1 hour', partition_by = device)",
        "PREPARE numbered_page (INT) AS SELECT v FROM numbered \
         WHERE device = $1 AND at >= '2026-01-01 01:00:00' ORDER BY v",
    ] {
        run(&cassie, &session, statement);
    }

    // Act
    let reads = ["EXECUTE numbered_page(2)", "EXECUTE numbered_page(-3)"].map(|sql| {
        let before = entries_scanned(&cassie);
        let rows = values(&cassie, &session, sql, &[]);
        (rows, entries_scanned(&cassie) - before)
    });

    // Assert
    assert_eq!(reads, [(vec![2], 1), (vec![3], 1)]);
}

/// Refs #1350
#[test]
fn should_keep_every_match_given_a_cast_that_changes_the_partition_value() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for (table, column_type) in [("texts", "TEXT"), ("padded", "CHAR(4)"), ("ints", "INT")] {
        run(
            &cassie,
            &session,
            &format!("CREATE TABLE {table} (device {column_type}, v BIGINT, at TIMESTAMP)"),
        );
        let device = if column_type == "INT" { "2" } else { "'d1'" };
        run(
            &cassie,
            &session,
            &format!("INSERT INTO {table} VALUES ({device}, 1, '2026-01-01 01:00:00')"),
        );
        run(
            &cassie,
            &session,
            &format!(
                "CREATE INDEX {table}_at ON {table} USING time_series (at) \
                 WITH (bucket_width = '1 hour', partition_by = device)"
            ),
        );
    }
    let since = "at >= '2026-01-01 01:00:00'";

    // Act
    let found = [
        format!("SELECT v FROM texts WHERE device = CAST('d1x' AS VARCHAR(2)) AND {since}"),
        format!("SELECT v FROM padded WHERE device = CAST('d1  ' AS CHAR(4)) AND {since}"),
        format!("SELECT v FROM ints WHERE device = CAST(1.6 AS INT) AND {since}"),
        format!("SELECT v FROM ints WHERE device = CAST('02' AS INT) AND {since}"),
    ]
    .map(|sql| values(&cassie, &session, &sql, &[]));

    // Assert
    assert_eq!(found, [vec![1], vec![1], vec![1], vec![1]]);
    assert_eq!(counter(&cassie, "bucket_native_hits"), 4);
}

/// Refs #1350. A `CHAR` parameter compares without its trailing blanks.
#[test]
fn should_keep_every_match_given_a_padded_character_parameter() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE indexed (device TEXT, v BIGINT, at TIMESTAMP)",
        "INSERT INTO indexed VALUES ('a', 1, '2026-01-01 01:00:00'), \
         ('a   ', 2, '2026-01-01 01:00:00')",
        "CREATE INDEX indexed_at ON indexed USING time_series (at) \
         WITH (bucket_width = '1 hour', partition_by = device)",
    ]);
    let script = ["device = $1", "$1 = device", "device = $1::text"].map(|filter| {
        let query = format!("SELECT v FROM indexed WHERE {filter} AND at >= '2026-01-01 01:00:00'");
        sql(&query).declare(&[1042]).bind(&["a   "]).returns(&["1"])
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
