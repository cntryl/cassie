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

pub(super) fn after_snapshot(pending: &[PendingIndexPublication]) {
    if let Some(pause) = PAUSE.take() {
        pause
            .snapshot
            .send(pending.to_vec())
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

fn prepare_vector_backfill(table: &str) -> (Arc<Midge>, VectorIndexRecord, serde_json::Value) {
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
