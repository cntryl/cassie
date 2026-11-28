//! Concurrent consumption of the same prepared vector publication.
use super::{CassieError, Midge, PendingIndexPublication};
use crate::adapter::DocumentWriteBatchOptions;
use crate::embeddings::{DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType};
use cassie_core::types::{DataType, FieldSchema, Schema};
use std::cell::RefCell;
use std::sync::{mpsc, Arc};
use std::time::Duration;

const GUARD: Duration = Duration::from_secs(10);

struct SnapshotPause {
    snapshot: mpsc::Sender<Vec<PendingIndexPublication>>,
    resume: mpsc::Receiver<()>,
}

thread_local! {
    static PAUSE: RefCell<Option<SnapshotPause>> = const { RefCell::new(None) };
}

pub(super) fn after_snapshot(pending: &[(PendingIndexPublication, Vec<u8>)]) {
    if let Some(pause) = PAUSE.take() {
        pause
            .snapshot
            .send(
                pending
                    .iter()
                    .map(|(publication, _)| publication.clone())
                    .collect(),
            )
            .expect("report captured journals");
        pause
            .resume
            .recv_timeout(GUARD)
            .expect("release before collection gate");
    }
}

struct Replay {
    snapshot: mpsc::Receiver<Vec<PendingIndexPublication>>,
    resume: mpsc::Sender<()>,
    completed: mpsc::Receiver<Result<(), CassieError>>,
    worker: std::thread::JoinHandle<()>,
}

impl Replay {
    fn start(midge: Arc<Midge>) -> Self {
        let (captured, snapshot) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            PAUSE.set(Some(SnapshotPause {
                snapshot: captured,
                resume: release,
            }));
            let result = midge.replay_pending_index_publications();
            done.send(result).expect("report replay outcome");
        });
        Self {
            snapshot,
            resume,
            completed,
            worker,
        }
    }

    fn release(self) -> Result<(), CassieError> {
        self.resume.send(()).expect("resume captured replay");
        let result = self
            .completed
            .recv_timeout(GUARD)
            .expect("replay completes");
        self.worker.join().expect("replay worker");
        result
    }
}

fn vector_fixture(table: &str) -> (Arc<Midge>, VectorIndexRecord, serde_json::Value) {
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("in-memory store"));
    midge
        .create_collection(
            table,
            Schema {
                fields: vec![
                    FieldSchema {
                        name: "body".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                    FieldSchema {
                        name: "embedding".into(),
                        data_type: DataType::Vector(Some(2)),
                        nullable: true,
                    },
                ],
            },
        )
        .expect("create vector table");
    midge
        .put_document(
            table,
            Some("row".into()),
            serde_json::json!({"body":"sample"}),
        )
        .expect("seed the document to backfill");
    let vector = VectorIndexRecord {
        collection: midge.canonical_collection_name(table),
        field: "embedding".into(),
        source_field: "body".into(),
        metadata: VectorIndexMetadata {
            provider: "manual".into(),
            model: "manual".into(),
            dimensions: 2,
            metric: DistanceMetric::L2,
            index_type: VectorIndexType::BruteForce,
            hnsw: None,
            hnsw_graph: None,
            ivfflat: None,
            ivfflat_training: None,
        },
    };
    let payload = serde_json::json!({"body":"sample", "embedding":[1.0,0.0]});
    (midge, vector, payload)
}

fn prepare_vector_backfill(table: &str) -> (Arc<Midge>, VectorIndexRecord, serde_json::Value) {
    let (midge, vector, payload) = vector_fixture(table);
    crate::adapter::set_index_publication_failure_point(true);
    let prepared = midge.publish_vector_index_with_backfill(
        &vector,
        None,
        vec![("row".into(), payload.clone())],
        &DocumentWriteBatchOptions::sync(midge.write_options_sync()),
    );
    crate::adapter::set_index_publication_failure_point(false);
    assert!(
        prepared.is_err(),
        "force failure after journaling the staged row"
    );

    (midge, vector, payload)
}

#[test]
fn should_skip_a_vector_publication_completed_by_another_replay() {
    // Arrange
    let table = "vector_replay_rows";
    let (midge, vector, payload) = prepare_vector_backfill(table);

    // Act
    let first = Replay::start(Arc::clone(&midge));
    let second = Replay::start(Arc::clone(&midge));
    let captured = first
        .snapshot
        .recv_timeout(GUARD)
        .expect("first replay snapshot");
    let also_captured = second
        .snapshot
        .recv_timeout(GUARD)
        .expect("second replay snapshot");
    assert_eq!(captured.len(), 1);
    assert!(captured[0].vector_backfill.is_some());
    assert_eq!(
        also_captured, captured,
        "both workers must hold the same prepared journal"
    );
    first
        .release()
        .expect("first replay publishes the vector index");
    let published_generation = midge
        .collection_generation(table)
        .expect("published generation");
    let replay = second.release();

    // Assert
    replay.expect("another replay already published and removed the staged row");
    assert_eq!(
        midge
            .collection_generation(table)
            .expect("generation after repeated replay"),
        published_generation
    );
    assert_eq!(
        midge
            .get_vector_index(&vector.collection, "embedding")
            .expect("read vector index"),
        Some(vector)
    );
    assert_eq!(
        midge
            .get_document(table, "row")
            .expect("read row")
            .expect("published row")
            .payload,
        payload
    );
    assert!(!midge
        .has_prepared_index_publication(table, &captured[0].index.name)
        .expect("journal removed"));
}

#[test]
fn should_leave_a_superseding_publication_for_its_own_replay() {
    // Arrange
    let table = "superseded_replay";
    let (midge, _, _) = prepare_vector_backfill(table);
    let stale = Replay::start(Arc::clone(&midge));
    let captured = stale
        .snapshot
        .recv_timeout(GUARD)
        .expect("first journal captured");
    assert_eq!(captured.len(), 1);
    midge
        .replay_pending_index_publications()
        .expect("complete first publication");
    let mut successor = captured[0].index.clone();
    successor.kind = super::IndexKind::Scalar;
    successor.field = "body".into();
    successor.fields = vec!["body".into()];
    crate::adapter::set_index_publication_failure_point(true);
    let interrupted = midge.put_index(&successor);
    crate::adapter::set_index_publication_failure_point(false);
    assert!(
        interrupted.is_err(),
        "prepare a replacement at the original journal key"
    );

    // Act
    stale.release().expect("skip the superseded entry");

    // Assert
    assert!(midge
        .has_prepared_index_publication(table, &successor.name)
        .expect("successor is still pending"));
    assert!(midge
        .get_index(table, &successor.name)
        .expect("published scalar index")
        .is_none());
    midge
        .replay_pending_index_publications()
        .expect("replay successor");
    assert_eq!(
        midge
            .get_index(table, &successor.name)
            .expect("read scalar index")
            .expect("published successor")
            .kind,
        super::IndexKind::Scalar
    );
}

#[test]
fn should_record_the_table_identity_for_rest_vector_recovery() {
    // Arrange
    let table = "rest_identity";
    let (midge, _, _) = prepare_vector_backfill(table);
    let relation_id = midge
        .collection_metadata(table)
        .expect("read collection metadata")
        .expect("vector table")
        .storage_id;

    // Act
    let records = midge
        .scan_database_families(&Midge::index_publication_prefix())
        .expect("scan journals");
    assert_eq!(records.len(), 1);
    let intent: PendingIndexPublication =
        serde_json::from_slice(&records[0].1).expect("decode journal");

    // Assert
    assert_ne!(relation_id, 0);
    assert_eq!(intent.index.relation_id(), Some(relation_id));
}

#[test]
fn should_preserve_legacy_vector_staging_when_the_relation_identity_is_ambiguous() {
    // Arrange
    let table = "legacy_rest_identity";
    let (midge, _, _) = prepare_vector_backfill(table);
    let journal_prefix = Midge::index_publication_prefix();
    let staging_prefix = crate::adapter::key_encoding::vector_backfill_row_prefix(None);
    let records = midge
        .scan_database_families(&journal_prefix)
        .expect("read prepared journal");
    let [(key, raw)] = records.as_slice() else {
        panic!("one REST journal expected")
    };
    let mut legacy: PendingIndexPublication =
        serde_json::from_slice(raw).expect("decode REST intent");
    legacy.index.clear_storage_ids();
    let legacy_bytes = serde_json::to_vec(&legacy).expect("encode pre-identity REST journal");
    let staged = midge
        .scan_database_families(&staging_prefix)
        .expect("read private rows");
    assert_eq!(staged.len(), 1);
    let mut tx = midge.begin_data_rw_tx_for(table).expect("hold old journal");
    tx.delete(key.clone())
        .expect("hold journal across name reuse");
    tx.commit(midge.write_options_sync())
        .expect("release old name");
    let replacement = replace_vector_table(&midge, table);
    assert_eq!(
        midge
            .collection_generation(table)
            .expect("replacement generation"),
        legacy.target_generation
    );
    let mut tx = midge
        .begin_data_rw_tx_for(table)
        .expect("restore legacy journal");
    tx.put(key.clone(), legacy_bytes.clone(), None)
        .expect("restore original bytes");
    tx.commit(midge.write_options_sync())
        .expect("persist legacy state");

    // Act
    let result = midge.replay_pending_index_publications();

    // Assert
    let diagnostic = result
        .expect_err("recovery requires a proven owner")
        .to_string();
    assert!(
        diagnostic.contains("identity")
            && diagnostic.contains("recovery")
            && diagnostic.contains(&legacy.index.name),
        "{diagnostic}"
    );
    assert_eq!(
        midge
            .scan_database_families(&journal_prefix)
            .expect("retained journal"),
        vec![(key.clone(), legacy_bytes)]
    );
    assert_eq!(
        midge
            .scan_database_families(&staging_prefix)
            .expect("retained staged rows"),
        staged
    );
    assert!(midge
        .get_vector_index(table, "embedding")
        .expect("inspect metadata")
        .is_none());
    assert!(midge
        .get_document(table, "row")
        .expect("no staged row")
        .is_none());
    assert_eq!(
        midge
            .get_document(table, "sentinel")
            .expect("read replacement")
            .expect("sentinel")
            .payload,
        replacement
    );
}

fn replace_vector_table(midge: &Midge, table: &str) -> serde_json::Value {
    let relation_id = || {
        midge
            .collection_metadata(table)
            .expect("table descriptor")
            .expect("table")
            .storage_id
    };
    let old_id = relation_id();
    let schema = midge.collection_schema(table).expect("original schema");
    midge.drop_collection(table).expect("drop old table");
    midge
        .create_collection(table, schema)
        .expect("recreate same name");
    assert_ne!(old_id, relation_id());
    midge
        .put_document(
            table,
            Some("sentinel".into()),
            serde_json::json!({"body":"replacement"}),
        )
        .expect("seed replacement once");
    midge
        .get_document(table, "sentinel")
        .expect("read sentinel")
        .expect("sentinel row")
        .payload
}

thread_local! {
    static JOURNAL_READY: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

pub(in crate::adapter) fn after_vector_journal() {
    if let Some(observer) = JOURNAL_READY.take() {
        observer();
    }
}

#[test]
fn should_hold_the_collection_gate_when_a_vector_backfill_reaches_durable_publication() {
    // Arrange
    let table = "direct_vector_gate";
    let (midge, vector, payload) = vector_fixture(table);
    let gate = midge.collection_write_gate(&vector.collection);
    let (journal_ready, boundary) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let (done, completed) = mpsc::channel();

    // Act
    let worker = std::thread::spawn(move || {
        JOURNAL_READY.set(Some(Box::new(move || {
            journal_ready.send(()).expect("journal persisted");
            release.recv_timeout(GUARD).expect("resume publication");
        })));
        let result = midge.publish_vector_index_with_backfill(
            &vector,
            None,
            vec![("row".into(), payload)],
            &DocumentWriteBatchOptions::sync(midge.write_options_sync()),
        );
        done.send(result).expect("report direct vector publication");
    });
    boundary
        .recv_timeout(GUARD)
        .expect("worker reached the durable journal");
    let gate_owned = gate.try_lock().is_none();
    resume.send(()).expect("release direct publisher");
    completed
        .recv_timeout(GUARD)
        .expect("publisher completed")
        .expect("publish vector index");
    worker.join().expect("publication worker");

    // Assert
    assert!(
        gate_owned,
        "a direct vector publisher exposed a prepared journal outside the collection gate"
    );
}
