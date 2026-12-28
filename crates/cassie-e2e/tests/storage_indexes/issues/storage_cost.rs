//! What a statement, a restart or a cleanup does to storage, counted rather than timed.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
#[cfg(feature = "replay-benchmark-observation")]
use cassie_storage::adapter::{observe_native_commits, NativeCommitObservation};
use cntryl_midge::{TransactionMode, WriteOptions};
use std::path::{Path, PathBuf};

struct Store {
    cassie: Cassie,
    session: CassieSession,
}

fn config() -> CassieRuntimeConfig {
    crate::support_sql::with_test_root_password(CassieRuntimeConfig::default())
}

impl Store {
    fn opened(cassie: Cassie) -> Self {
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("root", None);
        Self { cassie, session }
    }

    fn in_memory() -> Self {
        Self::opened(Cassie::new_in_memory_with_config(config()).expect("open Cassie"))
    }

    fn local(path: &Path) -> Self {
        Self::opened(Cassie::new_with_data_dir_and_config(path, config()).expect("open Cassie"))
    }

    fn run(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
            .rows()
            .to_vec()
    }

    #[cfg(feature = "replay-benchmark-observation")]
    /// Operations written to storage so far. Every operation of a transaction takes one
    /// sequence number, and each transaction two more.
    fn sequence(&self) -> u64 {
        self.cassie
            .midge
            .native_durability_metrics()
            .expect("storage metrics")
            .current_sequence
    }

    #[cfg(feature = "replay-benchmark-observation")]
    /// Engine-wide write-ahead log appends so far.
    fn appends(&self) -> u64 {
        self.cassie
            .midge
            .native_durability_metrics()
            .expect("storage metrics")
            .wal_append_count
    }

    #[cfg(feature = "replay-benchmark-observation")]
    fn observe_write(&self, sql: &str) -> (NativeCommitObservation, u64) {
        let before = self.appends();
        let (_, native) = observe_native_commits(|| self.run(sql));
        let appends = self.appends() - before;
        println!("{sql}: foreground native commits {native:?}, engine WAL appends {appends}");
        (native, appends)
    }

    fn data_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.cassie
            .midge
            .raw_scan_prefix(StorageFamily::Data, b"")
            .expect("scan the data family")
    }
}

fn data_path(label: &str) -> PathBuf {
    crate::support_sql::use_local_storage();
    PathBuf::from(crate::support_sql::data_dir(label))
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630. The row and its debt records take one commit and the maintenance that
/// is published before the answer at most one more.
#[test]
fn should_commit_a_single_row_write_at_most_twice() {
    // Arrange
    let path = data_path("commits-per-write");
    let store = Store::local(&path);
    store.run("CREATE TABLE plain (id INT PRIMARY KEY, v INT)");
    store.run("INSERT INTO plain VALUES (1, 1), (2, 2)");
    let writes = [
        "INSERT INTO plain VALUES (3, 3)",
        "UPDATE plain SET v = 4 WHERE id = 1",
        "DELETE FROM plain WHERE id = 2",
    ];

    // Act
    let commits = writes.map(|sql| store.observe_write(sql));

    // Assert
    for (sql, (native, appends)) in writes.into_iter().zip(commits) {
        assert_eq!(native.attempted, 2, "{sql}: {native:?}");
        assert_eq!(native.succeeded, 2, "{sql}: {native:?}");
        assert_eq!(native.local_buffered_attempts, 2, "{sql}: {native:?}");
        assert_eq!(native.primary_attempts, 1, "{sql}: {native:?}");
        assert_eq!(native.hash_maintenance_attempts, 1, "{sql}: {native:?}");
        assert_eq!(appends, 2, "{sql}: WAL appends");
    }
    drop(store);
    let _ = std::fs::remove_dir_all(path);
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630.
#[test]
fn should_count_hash_publication_separately_for_each_written_table() {
    // Arrange
    let path = data_path("commits-per-table");
    let store = Store::local(&path);
    store.run("CREATE TABLE first_table (id INT PRIMARY KEY)");
    store.run("CREATE TABLE second_table (id INT PRIMARY KEY)");
    store.run("BEGIN");
    store.run("INSERT INTO first_table VALUES (1)");
    store.run("INSERT INTO second_table VALUES (1)");

    // Act
    let (native, appends) = store.observe_write("COMMIT");

    // Assert
    assert_eq!(native.primary_attempts, 1, "{native:?}");
    assert_eq!(native.hash_maintenance_attempts, 2, "{native:?}");
    assert_eq!(native.succeeded, 3, "{native:?}");
    assert_eq!(appends, 3);
    drop(store);
    let _ = std::fs::remove_dir_all(path);
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630.
#[test]
fn should_publish_owned_stale_hashes_in_one_commit_per_table() {
    use cassie::catalog::ProjectionVerificationState::{Current, Stale};

    for with_checkpoint in [false, true] {
        // Arrange
        let path = PathBuf::from(crate::support_sql::data_dir("owned-stale-commits"));
        let store = Store::opened(
            Cassie::new_local_with_data_dir_and_config(&path, config()).expect("open local Cassie"),
        );
        store.run("CREATE TABLE growing (id INT PRIMARY KEY)");
        store.run("INSERT INTO growing SELECT x FROM generate_series(1, 512) AS s(x)");
        let write = if with_checkpoint {
            store.run("CREATE TABLE checkpoint (position INT PRIMARY KEY)");
            store.run("BEGIN");
            store.run("INSERT INTO growing VALUES (513)");
            store.run("INSERT INTO checkpoint VALUES (1)");
            "COMMIT"
        } else {
            "INSERT INTO growing VALUES (513)"
        };
        let midge = &store.cassie.midge;
        let growing = "postgres.public.growing";

        // Act
        let (native, appends) = store.observe_write(write);
        let published = midge.projection_manifest_snapshot(growing, true).unwrap();
        let (next_native, next_appends) = store.observe_write("INSERT INTO growing VALUES (514)");
        let next = midge.projection_manifest_snapshot(growing, true).unwrap();

        // Assert
        let expected = 2 + u64::from(with_checkpoint);
        assert_eq!(native.attempted, expected, "{native:?}");
        assert_eq!(native.succeeded, expected, "{native:?}");
        assert_eq!(native.primary_attempts, 1, "{native:?}");
        assert_eq!(native.hash_maintenance_attempts, expected - 1, "{native:?}");
        assert_eq!(appends, expected);
        assert_eq!(next_native.succeeded, 2, "{next_native:?}");
        assert_eq!(next_appends, 2);
        for (manifest, count) in [(published, 513), (next, 514)] {
            assert!(manifest.root.is_none());
            assert_eq!(manifest.metadata.hashes.root.state, Stale);
            assert_eq!(manifest.metadata.hashes.root.row_count, count);
        }
        if with_checkpoint {
            let checkpoint = midge
                .projection_manifest_snapshot("postgres.public.checkpoint", true)
                .unwrap();
            assert_eq!(checkpoint.metadata.hashes.root.state, Current);
            assert_eq!(checkpoint.root.unwrap().row_count, 1);
            assert_eq!(
                store.run("SELECT position FROM checkpoint"),
                [vec![Value::Int64(1)]]
            );
        }
        drop(store);
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #1630.
#[test]
fn should_recover_the_eager_root_after_crossing_the_local_row_limit_twice() {
    use cassie::catalog::ProjectionVerificationState::{Current, Stale};

    // Arrange
    let path = PathBuf::from(crate::support_sql::data_dir("local-hash-boundary"));
    let open =
        || Store::opened(Cassie::new_local_with_data_dir_and_config(&path, config()).unwrap());
    let store = open();
    let table = "postgres.public.boundary_rows";
    store.run("CREATE TABLE boundary_rows (id INT PRIMARY KEY)");
    store.run("INSERT INTO boundary_rows SELECT x FROM generate_series(1, 511) AS s(x)");
    let initial_generation = store.cassie.midge.collection_generation(table).unwrap();

    // Act
    let publications = [
        "INSERT INTO boundary_rows VALUES (512)",
        "INSERT INTO boundary_rows VALUES (513)",
        "DELETE FROM boundary_rows WHERE id = 513",
    ]
    .map(|sql| {
        let counts = store.observe_write(sql);
        let manifest = store
            .cassie
            .midge
            .projection_manifest_snapshot(table, true)
            .unwrap();
        (counts, manifest)
    });
    store.cassie.shutdown();
    drop(store);
    let reopened = open();
    let midge = &reopened.cassie.midge;
    let recovered = midge.projection_manifest_snapshot(table, true).unwrap();

    // Assert
    for ((native, appends), manifest) in &publications {
        assert_eq!(native.primary_attempts, 1);
        assert_eq!(native.hash_maintenance_attempts, 1);
        assert_eq!(native.attempted, 2);
        assert_eq!(native.succeeded, 2);
        assert_eq!(*appends, 2);
        assert_eq!(manifest.metadata.hashes.rows.state, Current);
    }
    let [(_, first), (_, stale), (_, last)] = publications;
    assert_eq!(first.root.unwrap().built_generation, initial_generation + 1);
    assert!(stale.root.is_none());
    assert_eq!(stale.metadata.hashes.root.state, Stale);
    assert_eq!(stale.metadata.hashes.root.row_count, 513);
    assert_eq!(last.metadata.hashes.root.state, Current);
    let root = last.root.unwrap();
    assert_eq!(root.row_count, 512);
    assert_eq!(root.built_generation, initial_generation + 3);
    assert_eq!(
        midge.collection_generation(table).unwrap(),
        root.built_generation
    );
    assert_eq!(recovered.root.unwrap().digest, root.digest);
    assert_eq!(recovered.rows, last.rows);
    assert!(!midge.has_projection_hash_maintenance_debt(table).unwrap());
    assert_eq!(
        reopened.run("SELECT count(*) FROM boundary_rows"),
        [vec![Value::Int64(512)]]
    );
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #1630.
#[test]
fn should_switch_hash_publication_at_the_resulting_row_limit() {
    use cassie::catalog::ProjectionVerificationState::{Current, Stale};

    // Arrange
    let store = Store::in_memory();
    store.run("CREATE TABLE bounded (id INT PRIMARY KEY)");
    store.run("INSERT INTO bounded SELECT x FROM generate_series(1, 511) AS s(x)");
    let table = "postgres.public.bounded";
    let write = |sql: &str| {
        #[cfg(feature = "replay-benchmark-observation")]
        let (_, native) = observe_native_commits(|| store.run(sql));
        #[cfg(not(feature = "replay-benchmark-observation"))]
        store.run(sql);
        let midge = &store.cassie.midge;
        let root = midge.root_hash(table).unwrap().map(|root| root.row_count);
        let metadata = midge.projection_metadata(table).unwrap().unwrap();
        assert!(!midge.has_projection_hash_maintenance_debt(table).unwrap());
        #[cfg(feature = "replay-benchmark-observation")]
        {
            let expected = if root.is_some() { 2 } else { 3 };
            assert_eq!(native.succeeded, expected, "{sql}: {native:?}");
            assert_eq!(native.primary_attempts, 1, "{sql}: {native:?}");
            assert_eq!(
                native.hash_maintenance_attempts,
                expected - 1,
                "{sql}: {native:?}"
            );
        }
        (
            root,
            metadata.hashes.root.state,
            metadata.hashes.root.row_count,
        )
    };

    // Act
    let at_limit = write("INSERT INTO bounded VALUES (512)");
    let over_limit = write("INSERT INTO bounded VALUES (513)");
    let back_at_limit = write("DELETE FROM bounded WHERE id = 513");

    // Assert
    assert_eq!(at_limit, (Some(512), Current, 512));
    assert_eq!(over_limit, (None, Stale, 513));
    assert_eq!(back_at_limit, (Some(512), Current, 512));
}

#[cfg(feature = "replay-benchmark-observation")]
/// Storage operations of swapping a rebuilt table of `rows` rows in by name.
fn swap_operations(rows: u64) -> u64 {
    let store = Store::in_memory();
    for table in ["live", "stage"] {
        store.run(&format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, a INT, b TEXT)"
        ));
        store.run(&format!("CREATE INDEX {table}_a ON {table} (a)"));
        store.run(&format!("CREATE INDEX {table}_b ON {table} (b)"));
        store.run(&format!(
            "INSERT INTO {table} SELECT x, x, 'v' FROM generate_series(1, {rows}) AS s(x)"
        ));
    }
    let before = store.sequence();
    for sql in [
        "BEGIN",
        "ALTER TABLE live RENAME TO old",
        "ALTER TABLE stage RENAME TO live",
        "COMMIT",
    ] {
        store.run(sql);
    }
    store.sequence() - before
}

#[cfg(feature = "replay-benchmark-observation")]
/// Records that are stored by name may move, at most a few for each row. Rows and index
/// entries stay where they are. Refs #2036.
#[test]
fn should_rename_a_table_without_rewriting_its_rows_as_well_as_index_entries() {
    // Arrange
    let (small, large) = (10, 110);
    let added_rows = 2 * (large - small);

    // Act
    let operations = [small, large].map(swap_operations);

    // Assert
    assert!(
        operations[1].saturating_sub(operations[0]) <= 3 * added_rows,
        "storage operations for {small} and {large} rows in each table: {operations:?}"
    );
}

/// Refs #2036.
#[test]
fn should_keep_the_answers_of_swapped_tables_after_a_restart() {
    // Arrange
    let path = data_path("table-swap");
    let store = Store::local(&path);
    store.run("CREATE TABLE live (id INT PRIMARY KEY, code TEXT UNIQUE)");
    store.run("CREATE TABLE stage (id INT PRIMARY KEY, code TEXT UNIQUE)");
    store.run("INSERT INTO live VALUES (1, 'a'), (2, 'b')");
    store.run("INSERT INTO stage VALUES (3, 'c'), (4, 'd')");
    for sql in [
        "BEGIN",
        "ALTER TABLE live RENAME TO old",
        "ALTER TABLE stage RENAME TO live",
        "COMMIT",
    ] {
        store.run(sql);
    }
    drop(store);

    // Act
    let reopened = Store::local(&path);
    let live = reopened.run("SELECT id FROM live WHERE code = 'd'");
    let old = reopened.run("SELECT id FROM old WHERE code = 'b'");
    let duplicate = reopened
        .cassie
        .execute_sql(
            &reopened.session,
            "INSERT INTO live VALUES (5, 'c')",
            vec![],
        )
        .map_err(|error| error.sql_state().to_owned());

    // Assert
    assert_eq!(live, [[Value::Int64(4)]]);
    assert_eq!(old, [[Value::Int64(2)]]);
    assert_eq!(duplicate.err().as_deref(), Some("23505"));
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2036.
#[test]
fn should_keep_the_answers_of_renamed_tables_after_a_swap_as_well_as_a_rollback() {
    // Arrange
    let store = Store::in_memory();
    for (table, id, code, body) in [("live", 1, "a", "red fox"), ("stage", 2, "b", "red owl")] {
        store.run(&format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, code TEXT UNIQUE, body TEXT)"
        ));
        store.run(&format!(
            "CREATE INDEX {table}_body ON {table} USING fulltext (body)"
        ));
        store.run(&format!(
            "INSERT INTO {table} VALUES ({id}, '{code}', '{body}')"
        ));
    }
    let swap = |end: &str| {
        for sql in [
            "BEGIN",
            "ALTER TABLE live RENAME TO old",
            "ALTER TABLE stage RENAME TO live",
            end,
        ] {
            store.run(sql);
        }
    };
    let answers = || {
        let duplicates = ["a", "b"].map(|code| {
            store
                .cassie
                .execute_sql(
                    &store.session,
                    &format!(
                        "INSERT INTO live VALUES (9, '{code}', '') ON CONFLICT (code) DO NOTHING"
                    ),
                    vec![],
                )
                .map(|result| result.command().to_owned())
                .expect("insert")
        });
        store.run("DELETE FROM live WHERE id = 9");
        (
            store.run("SELECT id FROM live WHERE search(body, 'red')"),
            store.run("SELECT id FROM live WHERE code IN ('a', 'b')"),
            duplicates,
        )
    };

    // Act
    swap("ROLLBACK");
    let rolled_back = answers();
    swap("COMMIT");
    let swapped = answers();

    // Assert
    let expected = |id: i64, inserts: [&str; 2]| {
        let rows = vec![vec![Value::Int64(id)]];
        (rows.clone(), rows, inserts.map(str::to_owned))
    };
    assert_eq!(rolled_back, expected(1, ["INSERT 0 0", "INSERT 0 1"]));
    assert_eq!(swapped, expected(2, ["INSERT 0 1", "INSERT 0 0"]));
}

/// Entries left in the data family after a table of `rows` rows was dropped.
fn entries_after_drop(rows: u64) -> usize {
    let store = Store::in_memory();
    store.run("CREATE TABLE dropped (id INT PRIMARY KEY, doc JSONB UNIQUE, v INT)");
    store.run("CREATE INDEX dropped_v ON dropped (v)");
    for id in 1..=rows {
        store.run(&format!(
            "INSERT INTO dropped VALUES ({id}, '{{\"n\": {id}}}', {id})"
        ));
    }
    store.run("DROP TABLE dropped");
    store.data_entries().len()
}

/// Refs #2037.
#[test]
fn should_leave_no_entry_of_a_dropped_table_with_a_unique_json_column() {
    // Arrange
    let rows = [1, 20];

    // Act
    let entries = rows.map(entries_after_drop);

    // Assert
    assert_eq!(
        entries[1], entries[0],
        "entries left after dropping {rows:?} rows: {entries:?}"
    );
}

fn segments(store: &Store) -> usize {
    store
        .data_entries()
        .iter()
        .filter(|(_, value)| value.starts_with(b"CBC1"))
        .count()
}

/// Refs #2050.
#[test]
fn should_remove_the_column_segments_that_an_update_replaced() {
    // Arrange
    let store = Store::in_memory();
    store.run("CREATE TABLE measured (id INT PRIMARY KEY, v INT)");
    store.run("INSERT INTO measured SELECT x, x FROM generate_series(1, 8) AS s(x)");
    store.run("CREATE INDEX measured_v ON measured USING column (v) WITH (segment_size = 2)");
    let built = segments(&store);

    // Act
    for value in 0..10 {
        store.run(&format!("UPDATE measured SET v = {value} WHERE id = 3"));
    }
    let updated = segments(&store);

    // Assert
    assert!(built > 0, "the index has column segments");
    assert_eq!(updated, built);
}

/// Refs #2041.
#[test]
fn should_rebuild_a_damaged_column_index_at_startup() {
    // Arrange
    let path = data_path("damaged-column-index");
    let store = Store::local(&path);
    store.run("CREATE TABLE measured (id INT PRIMARY KEY, v INT)");
    store.run("INSERT INTO measured VALUES (1, 10), (2, 20)");
    store.run("CREATE INDEX measured_v ON measured USING column (v) WITH (segment_size = 1)");
    let segment = store
        .data_entries()
        .into_iter()
        .find_map(|(key, value)| value.starts_with(b"CBC1").then_some(key))
        .expect("a column segment");
    let mut tx = store
        .cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("open a transaction");
    tx.put(segment, b"damaged".to_vec(), None)
        .expect("damage the segment");
    tx.commit(WriteOptions::sync()).expect("store the damage");
    drop(store);

    // Act
    let reopened = Store::local(&path);
    let rows = reopened.run("SELECT v FROM measured WHERE v = 20");
    let metrics = reopened.cassie.metrics();

    // Assert
    assert_eq!(rows, [[Value::Int64(20)]]);
    assert_eq!(metrics["column_batches"]["scans"], 1);
    assert_eq!(
        metrics["column_batches"]["decode_fallbacks"], 0,
        "the index was not rebuilt"
    );
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2008.
#[test]
fn should_have_the_row_count_of_a_table_after_a_restart() {
    // Arrange
    let path = data_path("reopened-cardinality");
    let store = Store::local(&path);
    store.run("CREATE TABLE counted (id INT PRIMARY KEY, v INT)");
    store.run("CREATE INDEX counted_v ON counted (v)");
    store.run("INSERT INTO counted SELECT x, x % 7 FROM generate_series(1, 2500) AS s(x)");
    store.cassie.shutdown();
    drop(store);

    // Act
    let reopened = Store::local(&path);
    let rows = reopened
        .cassie
        .catalog
        .get_cardinality_stats("postgres.public.counted")
        .map(|stats| stats.row_count);

    // Assert
    assert_eq!(rows, Some(2_500));
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}
