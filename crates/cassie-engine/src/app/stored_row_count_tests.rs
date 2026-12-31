//! The stored row count of a table after a failed step of its maintenance.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cassie_storage::adapter::{
    set_projection_hash_maintenance_failure_point,
    set_projection_metadata_persistence_failure_point, Midge,
};

use crate::app::{Cassie, ProjectionReplayBatch, ProjectionReplayEvent};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Storage {
    Memory,
    Local,
    Cloud,
}

/// A table `e`, with its storage directory when it has one.
struct Fixture {
    cassie: Cassie,
    storage: Storage,
    path: PathBuf,
}

/// The rows of a table, their stored count, whether a root hash covers them and
/// whether a marker says that work is pending.
#[derive(Debug, PartialEq)]
struct State {
    rows: Value,
    stored: u64,
    root: bool,
    marker: bool,
}

fn settled(rows: u32) -> State {
    State {
        rows: Value::Int64(i64::from(rows)),
        stored: u64::from(rows),
        root: true,
        marker: false,
    }
}

/// Like `settled`, for a table that is too large to be hashed with each write.
fn counted(rows: u32) -> State {
    State {
        root: false,
        ..settled(rows)
    }
}

fn open(storage: Storage, path: &Path) -> Cassie {
    let config = CassieRuntimeConfig::default();
    let cassie = match storage {
        Storage::Memory => Cassie::new_in_memory_with_config(config),
        Storage::Local => Cassie::new_local_with_data_dir_and_config(path, config),
        Storage::Cloud => {
            let midge = Midge::new_cloud_simulated_for_test(path, &config.database, false);
            Cassie::new_with_midge_and_config(Arc::new(midge.unwrap()), config)
        }
    }
    .unwrap();
    cassie.startup().unwrap();
    cassie
}

impl Fixture {
    fn with_rows(storage: Storage, rows: u32) -> Self {
        let path = std::env::temp_dir().join(format!("cassie-count-{}", uuid::Uuid::new_v4()));
        let fixture = Self {
            cassie: open(storage, &path),
            storage,
            path,
        };
        fixture.run("CREATE TABLE e (k INT)").unwrap();
        if rows > 0 {
            fixture.insert(0..rows);
        }
        fixture
    }

    fn table(&self) -> String {
        self.cassie.midge.canonical_collection_name("e")
    }

    fn run(&self, sql: &str) -> Result<Vec<Vec<Value>>, String> {
        let session = self.cassie.create_session("tester", None);
        self.cassie
            .execute_sql(&session, sql, vec![])
            .map(|result| result.rows().to_vec())
            .map_err(|error| error.to_string())
    }

    fn insert(&self, rows: std::ops::Range<u32>) {
        let values = rows.map(|row| format!("({row})")).collect::<Vec<_>>();
        let sql = format!("INSERT INTO e VALUES {}", values.join(", "));
        self.run(&sql).unwrap();
    }

    fn replay(&self, row: u32) {
        let batch = ProjectionReplayBatch {
            projection: self.table(),
            source_identity: "source".to_owned(),
            batch_id: format!("batch-{row}"),
            lag: 0,
            events: vec![ProjectionReplayEvent {
                event_id: format!("event-{row}"),
                checkpoint: format!("checkpoint-{row}"),
                position: Some(u64::from(row)),
                document_id: format!("replayed-{row}"),
                payload: Some(serde_json::json!({ "k": row })),
            }],
        };
        self.cassie.replay_projection_batch(batch).unwrap();
    }

    fn state(&self) -> State {
        let (midge, table) = (&self.cassie.midge, self.table());
        let metadata = midge.projection_metadata(&table).unwrap().unwrap();
        State {
            rows: self.run("SELECT count(*) FROM e WHERE k >= 0").unwrap()[0][0].clone(),
            stored: metadata.hashes.rows.row_count,
            root: midge.root_hash(&table).unwrap().is_some(),
            marker: midge.has_projection_hash_maintenance_debt(&table).unwrap(),
        }
    }

    fn restarted(mut self) -> Self {
        if self.storage != Storage::Memory {
            self.cassie.shutdown();
            drop(self.cassie);
            self.cassie = open(self.storage, &self.path);
        }
        self
    }

    fn remove(self) {
        self.cassie.shutdown();
        drop(self.cassie);
        if self.storage != Storage::Memory {
            std::fs::remove_dir_all(self.path).unwrap();
        }
    }
}

/// Refs #2748.
#[test]
fn should_count_a_pending_row_once_when_a_repair_rebuilds_the_hashes() {
    for (storage, scope) in [
        (Storage::Memory, "row"),
        (Storage::Memory, "range"),
        (Storage::Local, "row"),
        (Storage::Local, "range"),
    ] {
        // Arrange
        let fixture = Fixture::with_rows(storage, 537);
        fixture.run("VERIFY PROJECTION e MODE full").unwrap();
        set_projection_hash_maintenance_failure_point(true);
        fixture.insert(537..538);
        set_projection_hash_maintenance_failure_point(false);

        // Act
        let repair = fixture.run(&format!("REPAIR PROJECTION e SCOPE {scope}"));
        let repaired = fixture.state();
        fixture.insert(538..539);
        let written = fixture.state();
        let fixture = fixture.restarted();
        let restarted = fixture.state();
        fixture.remove();

        // Assert
        let case = format!("{storage:?} {scope}");
        assert!(repair.is_ok(), "{case}: {repair:?}");
        assert_eq!(repaired, settled(538), "{case}: repaired");
        assert_eq!(written, counted(539), "{case}: written");
        assert_eq!(restarted.stored, 539, "{case}: restarted");
    }
}

/// Refs #2751.
#[test]
fn should_keep_the_row_count_right_when_a_replay_follows_a_failed_metadata_write() {
    for storage in [Storage::Memory, Storage::Local, Storage::Cloud] {
        // Arrange
        let fixture = Fixture::with_rows(storage, 0);
        fixture.replay(1);
        fixture.insert(2..513);
        set_projection_metadata_persistence_failure_point(true);
        let removed = fixture
            .cassie
            .midge
            .delete_document(&fixture.table(), "replayed-1");
        set_projection_metadata_persistence_failure_point(false);

        // Act
        fixture.replay(600);
        let replayed = fixture.state();
        let fixture = fixture.restarted();
        let restarted = fixture.state();
        fixture.remove();

        // Assert
        assert!(removed.is_ok_and(|removed| removed), "{storage:?}");
        assert_eq!(replayed, settled(512), "{storage:?}: replayed");
        assert_eq!(restarted, settled(512), "{storage:?}: restarted");
    }
}

/// Refs #2748.
#[test]
fn should_stop_a_verification_at_its_timeout_while_a_writer_holds_the_table() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_timeout_ms = 300;
    let cassie = Cassie::new_in_memory_with_config(config).unwrap();
    cassie.startup().unwrap();
    let fixture = Fixture {
        cassie,
        storage: Storage::Memory,
        path: PathBuf::new(),
    };
    fixture.run("CREATE TABLE e (k INT)").unwrap();
    fixture.insert(0..3);
    let gate = fixture.cassie.midge.collection_write_gate(&fixture.table());
    let (sender, receiver) = std::sync::mpsc::channel();

    // Act
    let answer = std::thread::scope(|scope| {
        let writer = gate.lock();
        scope.spawn(|| sender.send(fixture.run("VERIFY PROJECTION e MODE full")));
        let answer = receiver.recv_timeout(std::time::Duration::from_secs(10));
        drop(writer);
        answer
    });

    // Assert
    let error = answer
        .expect("an answer while the table is held")
        .unwrap_err();
    assert!(error.contains("timeout"), "{error}");
}
