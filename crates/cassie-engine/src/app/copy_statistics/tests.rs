use std::sync::mpsc::{self, Receiver, Sender};

use super::{
    CopyStatistics, Outcome, Refresh, RefreshQueue, RefreshSource, MAX_PENDING, QUIET_PERIOD,
};
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::runtime::RuntimeState;
use crate::sql::ast::{CopyFormat, CopyStatement};
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const GUARD: Duration = Duration::from_secs(10);

pub(super) struct ScanPause {
    collection: String,
    entered: Sender<()>,
    resume: Receiver<()>,
}

pub(super) fn pause_scan(queue: &RefreshQueue, collection: &str) {
    let mut slot = queue.pause.lock();
    if slot
        .as_ref()
        .is_none_or(|pause| pause.collection != collection)
    {
        return;
    }
    let pause = slot.take().expect("registered scan pause");
    drop(slot);
    if pause.entered.send(()).is_ok() {
        let _ = pause.resume.recv_timeout(GUARD);
    }
}

fn fixture() -> (Cassie, CassieSession, String) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    sql(
        &cassie,
        &session,
        "CREATE TABLE copy_stats (id BIGINT PRIMARY KEY, score BIGINT)",
    );
    let table = crate::catalog::canonical_relation_name(
        &cassie.default_database,
        crate::catalog::DEFAULT_SCHEMA,
        "copy_stats",
    );
    (cassie, session, table)
}

fn sql(cassie: &Cassie, session: &CassieSession, statement: &str) {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| {
            panic!("{statement}: {error}");
        });
}

fn copy(cassie: &Cassie, session: &CassieSession, rows: &[u8]) {
    let statement = CopyStatement {
        table: "copy_stats".into(),
        columns: vec![],
        format: CopyFormat::Csv,
        header: false,
    };
    cassie
        .copy_from_csv_stdin(session, &statement, rows)
        .expect("COPY");
}

fn source(cassie: &Cassie, table: &str) -> (RefreshSource, Refresh) {
    let source = RefreshSource {
        midge: Arc::clone(&cassie.midge),
        catalog: cassie.publication_catalog.clone(),
        publication: Arc::clone(&cassie.catalog_publication),
        runtime: Arc::clone(&cassie.runtime),
        default_database: cassie.default_database.clone(),
    };
    let job = Refresh {
        collection: table.to_owned(),
        relation_id: cassie
            .catalog
            .collection_storage_id(table)
            .expect("relation ID"),
        family_id: cassie
            .midge
            .database_family(&cassie.default_database)
            .expect("native family")
            .id(),
        ready: Instant::now(),
        retry_delay: QUIET_PERIOD,
    };
    (source, job)
}

/// Refs #2701.
#[test]
fn should_finish_writes_while_copy_statistics_scan_is_paused() {
    // Arrange
    let (cassie, session, table) = fixture();
    let (entered, observed) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    *cassie.copy_statistics.queue.pause.lock() = Some(ScanPause {
        collection: table,
        entered,
        resume: paused,
    });
    copy(&cassie, &session, b"1,1\n");
    observed.recv_timeout(GUARD).expect("snapshot pinned");
    let (complete, completion) = mpsc::channel();
    let contender = cassie.clone();

    // Act
    let writes = std::thread::spawn(move || {
        let session = contender.create_session("root", None);
        copy(&contender, &session, b"2,2\n");
        sql(
            &contender,
            &session,
            "UPDATE copy_stats SET score = 3 WHERE id = 2",
        );
        complete.send(()).expect("write completion observer");
    });
    let while_paused = completion.recv_timeout(GUARD);
    let released = resume.send(());
    writes.join().expect("successful concurrent writes");

    // Assert
    while_paused.expect("writes finish before statistics resumes");
    released.expect("statistics was waiting for release");
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT id, score FROM copy_stats ORDER BY id",
            vec![],
        )
        .expect("read copied rows");
    assert_eq!(
        rows.rows(),
        &[
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Int64(3)],
        ]
    );
}

/// Refs #2701.
#[test]
fn should_retry_copy_statistics_after_truncate_of_the_same_relation() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n");
    let (source, job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    let outcome = source
        .refresh(&job, &controls, || {
            sql(&cassie, &session, "TRUNCATE copy_stats");
        })
        .expect("source validation");

    // Assert
    assert!(matches!(outcome, Outcome::Retry));
    assert!(cassie.catalog.get_cardinality_stats(&table).is_none());
}

/// Refs #2701.
#[test]
fn should_clear_only_the_truncated_databases_hint_given_shared_storage_ids() {
    // Arrange
    let (cassie, root, _) = fixture();
    cassie.copy_statistics.shutdown();
    sql(&cassie, &root, "CREATE DATABASE z_copy_stats");
    let tenant = cassie.create_session("root", Some("z_copy_stats".into()));
    sql(
        &cassie,
        &tenant,
        "CREATE TABLE copy_stats (id BIGINT PRIMARY KEY, score BIGINT)",
    );
    let target = "z_copy_stats.public.copy_stats";
    let foreign_name = "postgres.public.foreign_stats";
    let mut foreign = crate::catalog::CollectionMeta::new(foreign_name, None);
    foreign.storage_id = cassie
        .catalog
        .collection_storage_id(target)
        .expect("tenant storage ID");
    // Restored databases can retain the same physical ID in a different family.
    cassie
        .catalog
        .register_collection_meta_with_constraints(foreign, vec![], vec![]);
    cassie.catalog.hydrate_cardinality_stats(
        foreign_name,
        crate::catalog::CollectionCardinalityStats {
            row_count: 7,
            ..crate::catalog::CollectionCardinalityStats::default()
        },
    );
    copy(&cassie, &tenant, b"1,1\n");
    cassie
        .refresh_cardinality_stats(target)
        .expect("target statistics");

    // Act
    sql(&cassie, &tenant, "BEGIN");
    sql(&cassie, &tenant, "TRUNCATE copy_stats");
    sql(&cassie, &tenant, "COMMIT");

    // Assert
    assert!(cassie.catalog.get_cardinality_stats(target).is_none());
    assert_eq!(
        cassie
            .catalog
            .get_cardinality_stats(foreign_name)
            .map(|stats| stats.row_count),
        Some(7)
    );
}

/// Refs #2701.
#[test]
fn should_publish_exact_copy_statistics_only_to_the_live_catalog() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n2,1\n");
    let (source, job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    let outcome = source.refresh(&job, &controls, || {}).expect("refresh");

    // Assert
    assert!(matches!(outcome, Outcome::Complete));
    let hint = cassie
        .catalog
        .get_cardinality_stats(&table)
        .expect("planner hint");
    assert!(hint.hydrated);
    assert_eq!(hint.row_count, 2);
    assert_eq!(hint.fields["score"].distinct_count, 1);
    assert!(cassie
        .midge
        .get_cardinality_stats(&table)
        .expect("storage hint")
        .is_none());
    assert_eq!(
        cassie
            .runtime
            .copy_refresh
            .published
            .load(Ordering::Relaxed),
        1
    );
}

/// Refs #2774.
#[test]
fn should_commit_a_view_refresh_after_copy_statistics_were_published() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    sql(
        &cassie,
        &session,
        "CREATE MATERIALIZED VIEW copied AS SELECT count(*) AS n FROM copy_stats",
    );
    copy(&cassie, &session, b"1,1\n2,1\n");
    sql(&cassie, &session, "BEGIN");
    sql(&cassie, &session, "REFRESH MATERIALIZED VIEW copied");
    let (source, job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());
    let published = source.refresh(&job, &controls, || {}).expect("statistics");

    // Act
    let commit = cassie.execute_sql(&session, "COMMIT", vec![]);

    // Assert
    assert!(matches!(published, Outcome::Complete));
    assert!(commit.is_ok(), "{commit:?}");
}

/// Refs #2701.
#[test]
fn should_discard_copy_statistics_given_a_replacement_table() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n");
    let (source, job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    let outcome = source
        .refresh(&job, &controls, || {
            sql(&cassie, &session, "DROP TABLE copy_stats");
            sql(
                &cassie,
                &session,
                "CREATE TABLE copy_stats (id BIGINT PRIMARY KEY, score BIGINT)",
            );
            cassie
                .refresh_cardinality_stats(&table)
                .expect("replacement statistics");
        })
        .expect("source validation");

    // Assert
    assert!(matches!(outcome, Outcome::Complete));
    assert_eq!(
        cassie
            .catalog
            .get_cardinality_stats(&table)
            .map(|stats| stats.row_count),
        Some(0)
    );
    assert_eq!(
        cassie
            .runtime
            .copy_refresh
            .published
            .load(Ordering::Relaxed),
        0
    );
}

/// Refs #2701.
#[test]
fn should_discard_copy_statistics_after_the_source_is_renamed() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n");
    let (source, job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    let outcome = source
        .refresh(&job, &controls, || {
            sql(
                &cassie,
                &session,
                "ALTER TABLE copy_stats RENAME TO renamed_stats",
            );
        })
        .expect("source validation");

    // Assert
    assert!(matches!(outcome, Outcome::Complete));
    assert!(cassie.catalog.get_cardinality_stats(&table).is_none());
    assert_eq!(
        cassie
            .runtime
            .copy_refresh
            .published
            .load(Ordering::Relaxed),
        0
    );
    let rows = cassie
        .execute_sql(&session, "SELECT id FROM renamed_stats", vec![])
        .expect("rename retains copied rows");
    assert_eq!(rows.rows(), &[vec![Value::Int64(1)]]);
}

/// Refs #2701.
#[test]
fn should_discard_copy_statistics_after_refresh_is_canceled() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n");
    let (source, job) = source(&cassie, &table);
    let cancellation = QueryCancellationHandle::new();
    let controls = cassie
        .runtime
        .query_controls_with_cancellation(Instant::now(), cancellation.clone());

    // Act
    let outcome = source.refresh(&job, &controls, || cancellation.cancel());

    // Assert
    assert!(matches!(
        outcome,
        Err(cassie_runtime::CassieError::QueryCanceled)
    ));
    assert_eq!(
        cassie
            .runtime
            .copy_refresh
            .published
            .load(Ordering::Relaxed),
        0
    );
    let rows = cassie
        .execute_sql(&session, "SELECT id FROM copy_stats", vec![])
        .expect("cancellation retains copied rows");
    assert_eq!(rows.rows(), &[vec![Value::Int64(1)]]);
}

/// Refs #2701.
#[test]
fn should_ignore_a_queued_refresh_for_a_retired_database_family() {
    // Arrange
    let (cassie, session, table) = fixture();
    cassie.copy_statistics.shutdown();
    copy(&cassie, &session, b"1,1\n");
    let (source, mut job) = source(&cassie, &table);
    let controls = cassie.runtime.query_controls(Instant::now());
    sql(&cassie, &session, "CREATE DATABASE other_copy_stats");
    // Model the preserved table ID after a database image replaces the original family.
    job.family_id = cassie
        .midge
        .database_family("other_copy_stats")
        .expect("other family")
        .id();

    // Act
    let mut scanned = false;
    let outcome = source
        .refresh(&job, &controls, || {
            scanned = true;
        })
        .expect("retired request");

    // Assert
    assert!(matches!(outcome, Outcome::Complete));
    assert!(!scanned);
    assert_eq!(
        cassie
            .runtime
            .copy_refresh
            .published
            .load(Ordering::Relaxed),
        0
    );
}

/// Refs #2701.
#[test]
fn should_count_unique_copy_refresh_owners_toward_queue_capacity() {
    // Arrange
    let statistics = CopyStatistics::default();
    statistics.queue.state.lock().accepting = true;
    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).expect("runtime");
    statistics.submit(&runtime, "db.public.first", 1, 10);
    statistics.submit(&runtime, "other.public.first", 1, 20);
    statistics.submit(&runtime, "db.public.first", 1, 30);
    for relation in 2..MAX_PENDING - 1 {
        statistics.submit(
            &runtime,
            &format!("db.public.t{relation}"),
            relation as u64,
            10,
        );
    }

    // Act
    statistics.submit(&runtime, "db.public.first", 1, 10);
    statistics.submit(&runtime, "db.public.full", MAX_PENDING as u64, 10);

    // Assert
    let pending = statistics.queue.state.lock();
    assert_eq!(pending.jobs.len(), MAX_PENDING);
    assert_eq!(
        runtime.copy_refresh.submitted.load(Ordering::Relaxed),
        MAX_PENDING as u64 + 1
    );
    assert_eq!(runtime.copy_refresh.coalesced.load(Ordering::Relaxed), 1);
    assert_eq!(runtime.copy_refresh.refused.load(Ordering::Relaxed), 1);
}

/// Refs #2783.
#[test]
fn should_commit_every_schema_change_after_statistics_were_published() {
    // Arrange
    let changes = [
        "CREATE VIEW seen AS SELECT id FROM copy_stats",
        "CREATE MATERIALIZED VIEW counted AS SELECT count(*) AS n FROM copy_stats",
        "CREATE INDEX by_score ON copy_stats (score)",
        "ALTER TABLE copy_stats ADD COLUMN note TEXT",
        "CREATE SEQUENCE numbers",
        "TRUNCATE copy_stats",
        "DROP TABLE copy_stats",
    ];

    // Act
    let refused = changes
        .iter()
        .filter_map(|change| {
            let (cassie, session, table) = fixture();
            cassie.copy_statistics.shutdown();
            copy(&cassie, &session, b"1,1\n2,1\n");
            let (source, job) = source(&cassie, &table);
            sql(&cassie, &session, "BEGIN");
            if let Err(error) = cassie.execute_sql(&session, change, vec![]) {
                return Some(format!("{change}: {error}"));
            }
            let controls = cassie.runtime.query_controls(Instant::now());
            source
                .refresh(&job, &controls, || {})
                .expect("statistics refresh");
            let commit = cassie.execute_sql(&session, "COMMIT", vec![]);
            commit.err().map(|error| format!("{change}: {error}"))
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// On local storage the hashes of a written table are repaired later, so a
/// second write leaves no trace in the catalog.
///
/// Refs #2783.
#[test]
fn should_refuse_a_schema_change_when_the_rows_that_it_read_were_changed() {
    // Arrange
    // Every schema change that reads the rows of `copy_stats`.
    let changes: [&[&str]; 17] = [
        &["CREATE INDEX by_score ON copy_stats (score)"],
        &["CREATE UNIQUE INDEX by_score ON copy_stats (score)"],
        &["CREATE INDEX by_sum ON copy_stats ((score + id)) WHERE score > 0"],
        &["ALTER TABLE copy_stats ADD CONSTRAINT low CHECK (score < 500)"],
        &["ALTER TABLE copy_stats ADD CONSTRAINT one UNIQUE (score)"],
        &["ALTER TABLE copy_stats ALTER COLUMN score SET NOT NULL"],
        &["ALTER TABLE copy_stats ALTER COLUMN score TYPE TEXT USING score::TEXT"],
        &["ALTER TABLE copy_stats ADD COLUMN note BIGINT DEFAULT 4 CHECK (note > score)"],
        &["ALTER TABLE copy_stats ADD CONSTRAINT fk FOREIGN KEY (score) REFERENCES parent (id)"],
        &[
            "ALTER TABLE copy_stats ADD CONSTRAINT fk FOREIGN KEY (score) REFERENCES parent (id) NOT VALID",
            "ALTER TABLE copy_stats VALIDATE CONSTRAINT fk",
        ],
        &["ALTER TABLE parent ALTER COLUMN id TYPE BIGINT USING id + 0"],
        &[
            "CREATE TABLE child (a BIGINT REFERENCES copy_stats (id))",
            "INSERT INTO child VALUES (2)",
        ],
        &["ALTER DOMAIN low ADD CHECK (VALUE < 500)"],
        &["ALTER DOMAIN low SET NOT NULL"],
        &["ALTER TABLE copy_stats ADD COLUMN twice BIGINT GENERATED ALWAYS AS (score * 2) STORED"],
        &["ALTER TABLE copy_stats DROP CONSTRAINT copy_stats_pkey, ADD PRIMARY KEY (id, score)"],
        &["ALTER TABLE copy_stats ALTER COLUMN score SET NOT NULL, ALTER COLUMN score ADD GENERATED ALWAYS AS IDENTITY"],
    ];
    let directory = std::env::temp_dir().join(format!("cassie-read-fence-{}", std::process::id()));
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&directory, CassieRuntimeConfig::default())
            .expect("local Cassie");
    cassie.startup().expect("startup");
    cassie.copy_statistics.shutdown();
    let repair = cassie
        .begin_deferred_projection_hash_repair()
        .expect("repair owner");
    let [session, other] = ["a", "b"].map(|user| cassie.create_session(user, None));
    sql(
        &cassie,
        &session,
        "CREATE TABLE parent (id BIGINT PRIMARY KEY)",
    );
    sql(&cassie, &session, "INSERT INTO parent VALUES (1), (2)");
    sql(&cassie, &session, "CREATE DOMAIN low AS BIGINT");
    let table = crate::catalog::canonical_relation_name(
        &cassie.default_database,
        crate::catalog::DEFAULT_SCHEMA,
        "copy_stats",
    );
    let mut accepted = Vec::new();

    // Act
    for (change, recount) in changes
        .into_iter()
        .flat_map(|change| [(change, false), (change, true)])
    {
        sql(
            &cassie,
            &session,
            "CREATE TABLE copy_stats (id BIGINT PRIMARY KEY, score BIGINT, l low, \
             p BIGINT REFERENCES parent (id))",
        );
        copy(&cassie, &session, b"1,1,1,1\n2,1,1,1\n3,2,2,2\n");
        sql(&cassie, &session, "DELETE FROM copy_stats WHERE id = 1");
        let (source, job) = source(&cassie, &table);
        sql(&cassie, &session, "BEGIN");
        for statement in change {
            sql(&cassie, &session, statement);
        }
        if recount {
            let controls = cassie.runtime.query_controls(Instant::now());
            source.refresh(&job, &controls, || {}).expect("recount");
        }
        sql(
            &cassie,
            &other,
            "UPDATE copy_stats SET score = NULL, l = 999 WHERE id = 2",
        );
        let commit = cassie.execute_sql(&session, "COMMIT", vec![]);
        if !commit.is_err_and(|error| error.sql_state() == "40001") {
            accepted.push((change, recount));
        }
        sql(&cassie, &session, "DROP TABLE copy_stats");
    }
    drop(repair);
    drop(cassie);
    let _ = std::fs::remove_dir_all(&directory);

    // Assert
    assert_eq!(accepted, []);
}

/// Refs #2783.
#[test]
fn should_never_commit_a_row_without_its_parent_in_a_new_table() {
    // Arrange
    let children: [&[&str]; 5] = [
        &[
            "CREATE TABLE child (a BIGINT REFERENCES copy_stats (id))",
            "INSERT INTO child VALUES (2)",
        ],
        &[
            "CREATE TABLE child (a BIGINT REFERENCES copy_stats (id) DEFERRABLE INITIALLY DEFERRED)",
            "INSERT INTO child VALUES (2)",
        ],
        &[
            "CREATE TABLE child (a BIGINT REFERENCES copy_stats (id))",
            "INSERT INTO child VALUES (3)",
            "UPDATE child SET a = 2",
        ],
        &[
            "CREATE TABLE first (a BIGINT REFERENCES copy_stats (id))",
            "ALTER TABLE first RENAME TO child",
            "INSERT INTO child SELECT 2",
        ],
        &[
            "CREATE TABLE child (a BIGINT)",
            "INSERT INTO child VALUES (2)",
            "ALTER TABLE child ADD FOREIGN KEY (a) REFERENCES copy_stats (id)",
        ],
    ];
    let writes = [
        "UPDATE copy_stats SET id = 555 WHERE id = 2",
        "DELETE FROM copy_stats WHERE id = 2",
    ];
    let directory = std::env::temp_dir().join(format!("cassie-new-child-{}", std::process::id()));
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&directory, CassieRuntimeConfig::default())
            .expect("local Cassie");
    cassie.startup().expect("startup");
    cassie.copy_statistics.shutdown();
    let repair = cassie
        .begin_deferred_projection_hash_repair()
        .expect("repair owner");
    let [session, other] = ["a", "b"].map(|user| cassie.create_session(user, None));
    let mut orphans = Vec::new();

    // Act
    for (child, write) in children
        .into_iter()
        .flat_map(|child| writes.map(|write| (child, write)))
    {
        for setup in [
            "CREATE TABLE copy_stats (id BIGINT PRIMARY KEY, score BIGINT)",
            "INSERT INTO copy_stats VALUES (1, 1), (2, 1), (3, 2)",
            "UPDATE copy_stats SET score = 5 WHERE id = 1",
            "BEGIN",
        ] {
            sql(&cassie, &session, setup);
        }
        for statement in child {
            sql(&cassie, &session, statement);
        }
        sql(&cassie, &other, write);
        if cassie.execute_sql(&session, "COMMIT", vec![]).is_ok() {
            orphans.push((child, write));
            sql(&cassie, &session, "DROP TABLE child");
        }
        sql(&cassie, &session, "DROP TABLE copy_stats");
    }
    drop(repair);
    drop(cassie);
    let _ = std::fs::remove_dir_all(&directory);

    // Assert
    assert!(orphans.is_empty(), "{orphans:?}");
}
