//! A time-series index returns the same rows as the table, also for the
//! timestamps that have no calendar bucket: the infinities and the years
//! before 1 or after 9999.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use serde_json::{json, Value as JsonValue};

use super::support_sql as support;

/// Ids 1 to 9, where 6 has no timestamp at all.
const TIMESTAMPS: [Option<&str>; 9] = [
    Some("infinity"),
    Some("2026-05-01 00:00:00"),
    Some("-infinity"),
    Some("0044-03-15 12:00:00 BC"),
    Some("10000-01-01 00:00:00"),
    None,
    Some("2026-01-01 00:00:00"),
    Some("9999-12-31 23:59:59.999999"),
    Some("0001-01-01 00:00:00"),
];

/// Predicates over `at` and the ids PostgreSQL 18.6 returns for them.
const PREDICATES: [(&str, &[i64]); 11] = [
    ("at > '2026-01-01 00:00:00'", &[1, 2, 5, 8]),
    ("at >= '2026-01-01 00:00:00'", &[1, 2, 5, 7, 8]),
    ("at < '2026-01-01 00:00:00'", &[3, 4, 9]),
    ("at <= '0044-03-15 12:00:00 BC'", &[3, 4]),
    ("at > '-infinity'", &[1, 2, 4, 5, 7, 8, 9]),
    ("at >= 'infinity'", &[1]),
    ("at < '-infinity'", &[]),
    ("at <= 'infinity'", &[1, 2, 3, 4, 5, 7, 8, 9]),
    (
        "at BETWEEN '-infinity' AND '0001-01-01 00:00:00'",
        &[3, 4, 9],
    ),
    ("at > '9999-12-31 23:59:59'", &[1, 5, 8]),
    (
        "at > '0044-03-15 12:00:00 BC' AND at < '10000-01-01 00:00:00'",
        &[2, 7, 8, 9],
    ),
];

/// The index definitions under test, by the table that carries them.
const INDEXED: [(&str, &str); 2] = [
    ("hourly", "(at) WITH (bucket_width = '1 hour')"),
    (
        "weekly",
        "(at) WITH (bucket_width = '7 days', partition_by = tenant)",
    ),
];

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

fn ids(cassie: &Cassie, session: &CassieSession, table: &str, predicate: &str) -> Vec<i64> {
    let statement = format!("SELECT id FROM {table} WHERE {predicate} ORDER BY id");
    cassie
        .execute_sql(session, &statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .iter()
        .map(|row| match row.first() {
            Some(Value::Int64(id)) => *id,
            other => panic!("expected an id, got {other:?}"),
        })
        .collect()
}

fn create_table(cassie: &Cassie, session: &CassieSession, table: &str, column_type: &str) {
    run(
        cassie,
        session,
        &format!("CREATE TABLE {table} (id INT, tenant TEXT, at {column_type})"),
    );
}

fn create_index(cassie: &Cassie, session: &CassieSession, table: &str, definition: &str) {
    run(
        cassie,
        session,
        &format!("CREATE INDEX {table}_at ON {table} USING time_series {definition}"),
    );
}

fn insert_rows(
    cassie: &Cassie,
    session: &CassieSession,
    table: &str,
    rows: &[(usize, Option<&str>)],
) {
    let values = rows
        .iter()
        .map(|(id, at)| {
            let tenant = if id % 2 == 0 { "a" } else { "b" };
            let at = at.map_or_else(|| "NULL".to_owned(), |at| format!("'{at}'"));
            format!("({id}, '{tenant}', {at})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    run(
        cassie,
        session,
        &format!("INSERT INTO {table} VALUES {values}"),
    );
}

fn all_rows() -> Vec<(usize, Option<&'static str>)> {
    (1..).zip(TIMESTAMPS).collect()
}

/// A table without an index and two with one. The first index is created
/// before the rows, the second after them.
fn seed(cassie: &Cassie, session: &CassieSession, column_type: &str) {
    create_table(cassie, session, "plain", column_type);
    insert_rows(cassie, session, "plain", &all_rows());
    for (position, (table, definition)) in INDEXED.into_iter().enumerate() {
        create_table(cassie, session, table, column_type);
        if position == 0 {
            create_index(cassie, session, table, definition);
        }
        insert_rows(cassie, session, table, &all_rows());
        if position != 0 {
            create_index(cassie, session, table, definition);
        }
    }
}

fn expected_answers() -> Vec<(String, Vec<i64>)> {
    PREDICATES
        .iter()
        .map(|(predicate, ids)| ((*predicate).to_owned(), ids.to_vec()))
        .collect()
}

fn answers(cassie: &Cassie, session: &CassieSession, table: &str) -> Vec<(String, Vec<i64>)> {
    PREDICATES
        .iter()
        .map(|(predicate, _)| {
            (
                (*predicate).to_owned(),
                ids(cassie, session, table, predicate),
            )
        })
        .collect()
}

fn counter(cassie: &Cassie, name: &str) -> u64 {
    cassie.metrics()["time_series"][name]
        .as_u64()
        .expect("time-series counter")
}

#[test]
fn should_return_every_timestamp_through_a_time_series_index() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);

    for column_type in ["TIMESTAMP", "TIMESTAMPTZ"] {
        seed(&cassie, &session, column_type);

        // Act
        let plain = answers(&cassie, &session, "plain");
        let indexed = INDEXED.map(|(table, _)| answers(&cassie, &session, table));

        // Assert
        assert_eq!(plain, expected_answers(), "{column_type}");
        for answered in indexed {
            assert_eq!(answered, expected_answers(), "{column_type}");
        }
        for table in ["plain", "hourly", "weekly"] {
            run(&cassie, &session, &format!("DROP TABLE {table}"));
        }
    }
    assert!(counter(&cassie, "bucket_native_hits") > 0);
    assert_eq!(counter(&cassie, "fallback_scans"), 0);
}

#[test]
fn should_bind_unbounded_range_ends_as_parameters() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed(&cassie, &session, "TIMESTAMP");
    let statement = "SELECT id FROM hourly WHERE at >= $1 AND at <= $2 ORDER BY id";

    // Act
    let rows = cassie
        .execute_sql(
            &session,
            statement,
            vec![
                Value::String("-infinity".to_owned()),
                Value::String("infinity".to_owned()),
            ],
        )
        .expect("parameterized range");

    // Assert
    let returned = rows
        .rows()
        .iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        returned,
        [1, 2, 3, 4, 5, 7, 8, 9].map(Value::Int64).to_vec()
    );
}

#[test]
fn should_follow_rows_that_move_outside_the_calendar_buckets() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed(&cassie, &session, "TIMESTAMP");

    for (table, _) in INDEXED {
        // Act
        run(
            &cassie,
            &session,
            &format!("UPDATE {table} SET at = '-infinity' WHERE id = 2"),
        );
        run(
            &cassie,
            &session,
            &format!("UPDATE {table} SET at = '0044-03-15 12:00:00 BC' WHERE id = 1"),
        );
        run(
            &cassie,
            &session,
            &format!("UPDATE {table} SET at = '2026-05-01 00:00:00' WHERE id = 4"),
        );
        run(
            &cassie,
            &session,
            &format!("DELETE FROM {table} WHERE id = 5"),
        );
        insert_rows(
            &cassie,
            &session,
            table,
            &[(10, Some("294276-12-31 23:59:59"))],
        );
        let later = ids(&cassie, &session, table, "at >= '2026-01-01 00:00:00'");
        let earlier = ids(&cassie, &session, table, "at < '2026-01-01 00:00:00'");

        // Assert
        assert_eq!(later, [4, 7, 8, 10], "{table}");
        assert_eq!(earlier, [1, 2, 3, 9], "{table}");
    }
    assert_eq!(counter(&cassie, "fallback_scans"), 0);
}

struct Sidecar {
    entries: Vec<(Vec<u8>, Vec<u8>)>,
    counts: Vec<(Vec<u8>, Vec<u8>)>,
    manifest_key: Vec<u8>,
    manifest: JsonValue,
}

fn scan(cassie: &Cassie, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, prefix)
        .expect("index records")
}

fn sidecar(cassie: &Cassie, table: &str) -> Sidecar {
    let collection = cassie.catalog.get_schema(table).expect("table").collection;
    let index = cassie
        .catalog
        .get_index(&collection, &format!("{table}_at"))
        .expect("index")
        .name;
    let entries = cassie
        .midge
        .time_series_index_prefix_for_diagnostics(&collection, &index)
        .expect("entry prefix");
    let counts = cassie
        .midge
        .time_series_bucket_count_prefix_for_diagnostics(&collection, &index)
        .expect("count prefix");
    let manifest_key = cassie
        .midge
        .time_series_manifest_key_for_diagnostics(&collection, &index)
        .expect("manifest key");
    let manifest = cassie
        .midge
        .raw_get(StorageFamily::Data, &manifest_key)
        .expect("read manifest")
        .expect("manifest");
    Sidecar {
        entries: scan(cassie, &entries),
        counts: scan(cassie, &counts),
        manifest_key,
        manifest: serde_json::from_slice(&manifest).expect("manifest JSON"),
    }
}

/// Seeds `events` and then leaves its index the way an earlier build wrote it:
/// rows without a calendar bucket have no entry, count or place in the total.
fn seed_index_without_unbucketed_rows(cassie: &Cassie, session: &CassieSession) {
    let (bucketed, unbucketed): (Vec<_>, Vec<_>) = all_rows()
        .into_iter()
        .partition(|(id, _)| [2, 6, 7, 8, 9].contains(id));
    create_table(cassie, session, "events", "TIMESTAMP");
    create_index(
        cassie,
        session,
        "events",
        "(at) WITH (bucket_width = '1 hour')",
    );
    insert_rows(cassie, session, "events", &bucketed);
    let before = sidecar(cassie, "events");
    insert_rows(cassie, session, "events", &unbucketed);
    let after = sidecar(cassie, "events");

    for (entries, known) in [
        (&after.entries, &before.entries),
        (&after.counts, &before.counts),
    ] {
        for (key, _) in entries {
            if !known.iter().any(|(earlier, _)| earlier == key) {
                cassie
                    .midge
                    .raw_delete(StorageFamily::Data, key)
                    .expect("drop a later record");
            }
        }
    }
    let mut manifest = after.manifest;
    manifest["total_membership"] = before.manifest["total_membership"].clone();
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &after.manifest_key,
            &serde_json::to_vec(&manifest).expect("encode manifest"),
        )
        .expect("write the earlier total");
}

#[test]
fn should_keep_every_timestamp_in_the_index_after_a_restart() {
    // Arrange
    let path = support::data_dir("time-series-every-timestamp-restart");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed(&cassie, &session, "TIMESTAMP");
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("restarted cassie");
    restarted.startup().expect("restart");
    let session = restarted.create_session("tester", None);
    let indexed = INDEXED.map(|(table, _)| answers(&restarted, &session, table));

    // Assert
    for answered in indexed {
        assert_eq!(answered, expected_answers());
    }
    assert!(counter(&restarted, "bucket_native_hits") > 0);
    assert_eq!(counter(&restarted, "fallback_scans"), 0);
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_an_index_that_lacks_entries_for_rows_during_restart() {
    // Arrange
    let path = support::data_dir("time-series-every-timestamp-upgrade");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed_index_without_unbucketed_rows(&cassie, &session);
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("restarted cassie");
    restarted.startup().expect("restart");
    let session = restarted.create_session("tester", None);
    let answered = answers(&restarted, &session, "events");

    // Assert
    assert_eq!(answered, expected_answers());
    let rebuilt = sidecar(&restarted, "events");
    assert_eq!(rebuilt.entries.len(), 8);
    assert_eq!(rebuilt.manifest["total_membership"], json!(8));
    assert_eq!(counter(&restarted, "fallback_scans"), 0);
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_the_missing_entries_of_a_restored_database() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed_index_without_unbucketed_rows(&cassie, &session);
    let mut backup = cassie.begin_database_backup("postgres").expect("backup");
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("image chunk") {
        image.extend_from_slice(&chunk);
    }

    // Act
    let mut restore = cassie.begin_database_restore("restored").expect("staging");
    restore.push_chunk(&image).expect("image");
    restore.finish().expect("publish");
    let restored = cassie.create_session("tester", Some("restored".to_owned()));
    let answered = answers(&cassie, &restored, "events");

    // Assert
    assert_eq!(answered, expected_answers());
    assert_eq!(counter(&cassie, "fallback_scans"), 0);
}

/// Too small to rebuild the index of 401 rows, large enough to query them.
const SMALL_BUDGET: usize = 224 * 1024;

/// Seeds `events` with an infinity row and an index that is behind its table.
fn seed_index_behind_its_table(cassie: &Cassie, session: &CassieSession) {
    create_table(cassie, session, "events", "TIMESTAMP");
    run(
        cassie,
        session,
        "INSERT INTO events (id, tenant, at) \
         SELECT i, 't' || (i % 3), TIMESTAMP '2026-01-01 00:00:00' + (i || ' minutes')::interval \
         FROM generate_series(1, 400) AS g(i)",
    );
    run(
        cassie,
        session,
        "INSERT INTO events VALUES (401, 't1', 'infinity')",
    );
    create_index(
        cassie,
        session,
        "events",
        "(at) WITH (bucket_width = '1 hour', partition_by = tenant)",
    );
    let index = sidecar(cassie, "events");
    let mut manifest = index.manifest;
    let generation = manifest["generation"].as_u64().expect("generation");
    manifest["generation"] = json!(generation - 1);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &index.manifest_key,
            &serde_json::to_vec(&manifest).expect("encode manifest"),
        )
        .expect("leave the index behind");
}

#[test]
fn should_restore_a_database_whose_index_repair_does_not_fit() {
    // Arrange
    let source = support::new_in_memory_cassie().expect("source");
    source.startup().expect("startup");
    let session = source.create_session("tester", None);
    seed_index_behind_its_table(&source, &session);
    let mut backup = source.begin_database_backup("postgres").expect("backup");
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("image chunk") {
        image.extend_from_slice(&chunk);
    }
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("config"));
    config.limits.query_memory_budget_bytes = SMALL_BUDGET;
    let target = Cassie::new_in_memory_with_config(config).expect("target");
    target.startup().expect("startup");

    // Act
    let mut restore = target.begin_database_restore("restored").expect("staging");
    restore.push_chunk(&image).expect("image");
    let published = restore.finish();

    // Assert
    published.expect("publish");
    let restored = target.create_session("tester", Some("restored".to_owned()));
    let reported = target
        .execute_sql(
            &restored,
            "SELECT artifact FROM pg_catalog.pg_maintenance_debt",
            vec![],
        )
        .expect("maintenance debt");
    assert!(
        format!("{:?}", reported.rows()).contains("time_series_repair:events_at"),
        "{:?}",
        reported.rows()
    );
    assert_eq!(
        ids(&target, &restored, "events", "at >= 'infinity'"),
        vec![401]
    );
    assert_eq!(counter(&target, "bucket_native_hits"), 0);
}
