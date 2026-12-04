//! Concurrent consumption of the same prepared vector publication.
use super::{CassieError, IndexKind, IndexMeta, Midge, PendingIndexPublication};
use crate::adapter::DocumentWriteBatchOptions;
use crate::embeddings::{DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType};
use cassie_core::types::{DataType, FieldSchema, Schema};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc};
use std::time::Duration;

#[test]
fn should_search_only_the_owning_database_journal_for_targeted_index_recovery() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
    midge
        .create_database("peer", None)
        .expect("create peer database");
    let target = "postgres.public.target_journal";
    let peer = "peer.public.peer_journal";
    let mut tx = midge.begin_data_rw_tx_for(peer).expect("open peer storage");
    tx.put(
        Midge::index_publication_key(peer, "idx"),
        b"malformed".to_vec(),
        None,
    )
    .expect("seed a malformed peer index publication");
    tx.commit(midge.write_options_buffered())
        .expect("commit peer publication");

    // Act
    let target_recovery = midge.recover_prepared_index_with_held_collection_gate(target, "idx");
    let peer_recovery = midge.recover_prepared_index_with_held_collection_gate(peer, "idx");

    // Assert
    assert!(!target_recovery.expect("unrelated journal is not read"));
    assert!(
        peer_recovery.is_err(),
        "the selected journal still validates"
    );
}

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
        &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
    );
    crate::adapter::set_index_publication_failure_point(false);
    assert!(
        prepared.is_err(),
        "force failure after journaling the staged row"
    );

    (midge, vector, payload)
}

#[derive(Debug, PartialEq)]
struct PublicationTableSnapshot {
    generation: u64,
    row: Option<serde_json::Value>,
    vector_index: Option<VectorIndexRecord>,
    sql_index: Option<IndexMeta>,
}

fn publication_table_snapshot(
    midge: &Midge,
    table: &str,
    row_id: &str,
    index_name: &str,
) -> PublicationTableSnapshot {
    PublicationTableSnapshot {
        generation: midge
            .collection_generation(table)
            .expect("read collection generation"),
        row: midge
            .get_document(table, row_id)
            .expect("read collection row")
            .map(|document| document.payload),
        vector_index: midge
            .get_vector_index(table, "embedding")
            .expect("read vector index metadata"),
        sql_index: midge
            .get_index(table, index_name)
            .expect("read SQL index metadata"),
    }
}

fn vector_sql_index_metadata(
    collection: &str,
    name: &str,
    field: &str,
    kind: IndexKind,
) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: collection.to_owned(),
        name: name.to_owned(),
        field: field.to_owned(),
        fields: vec![field.to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind,
        unique: false,
        options: BTreeMap::new(),
    }
}

#[derive(Debug, PartialEq)]
struct PublicationArtifacts {
    journals: Vec<(Vec<u8>, Vec<u8>)>,
    staging: Vec<(Vec<u8>, Vec<u8>)>,
    applied_markers: Vec<(Vec<u8>, Vec<u8>)>,
}

fn publication_artifacts(midge: &Midge) -> PublicationArtifacts {
    PublicationArtifacts {
        journals: midge
            .scan_database_families(&Midge::index_publication_prefix())
            .expect("read index publication journals"),
        staging: midge
            .scan_database_families(&crate::adapter::key_encoding::vector_backfill_row_prefix(
                None,
            ))
            .expect("read vector backfill staging"),
        applied_markers: midge
            .scan_database_families(&crate::adapter::key_encoding::vector_backfill_applied_prefix())
            .expect("read vector backfill applied markers"),
    }
}

fn object_id_counter(midge: &Midge) -> Option<Vec<u8>> {
    let tx = midge
        .schema_tx(cntryl_midge::TransactionMode::ReadOnly)
        .expect("read schema object-id counter");
    tx.get(&crate::adapter::key_encoding::object_id_counter_key())
        .expect("read schema object-id counter value")
        .map(|value| value.to_vec())
}

#[test]
fn should_reject_vector_publication_when_sql_metadata_targets_another_collection_before_staging() {
    // Arrange
    let source = "descriptor_source";
    let target = "descriptor_target";
    let index_name = "descriptor_vector_idx";
    let (midge, vector, payload) = vector_fixture(source);
    let schema = midge.collection_schema(source).expect("source schema");
    midge
        .create_collection(target, schema)
        .expect("create metadata target");
    midge
        .put_document(
            target,
            Some("sentinel".into()),
            serde_json::json!({"body":"target"}),
        )
        .expect("seed metadata target");
    let metadata = vector_sql_index_metadata(target, index_name, "embedding", IndexKind::Vector);
    let source_before = publication_table_snapshot(&midge, source, "row", index_name);
    let target_before = publication_table_snapshot(&midge, target, "sentinel", index_name);
    let artifacts_before = publication_artifacts(&midge);
    let object_id_counter_before = object_id_counter(&midge);
    assert_eq!(artifacts_before.journals, []);
    assert_eq!(artifacts_before.staging, []);
    assert_eq!(artifacts_before.applied_markers, []);

    // Act
    let result = midge.publish_vector_index_with_backfill(
        &vector,
        Some(&metadata),
        vec![("row".into(), payload)],
        &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
    );

    // Assert
    assert!(result.is_err(), "collection descriptors must agree");
    assert_eq!(publication_artifacts(&midge), artifacts_before);
    assert_eq!(object_id_counter(&midge), object_id_counter_before);
    assert_eq!(
        publication_table_snapshot(&midge, source, "row", index_name),
        source_before
    );
    assert_eq!(
        publication_table_snapshot(&midge, target, "sentinel", index_name),
        target_before
    );
}

#[test]
fn should_reject_vector_publication_when_sql_metadata_targets_another_field_before_staging() {
    // Arrange
    let table = "descriptor_field_mismatch";
    let index_name = "descriptor_field_idx";
    let (midge, vector, payload) = vector_fixture(table);
    let metadata = vector_sql_index_metadata(table, index_name, "body", IndexKind::Vector);
    let table_before = publication_table_snapshot(&midge, table, "row", index_name);
    let artifacts_before = publication_artifacts(&midge);
    let object_id_counter_before = object_id_counter(&midge);
    assert_eq!(artifacts_before.journals, []);
    assert_eq!(artifacts_before.staging, []);
    assert_eq!(artifacts_before.applied_markers, []);

    // Act
    let result = midge.publish_vector_index_with_backfill(
        &vector,
        Some(&metadata),
        vec![("row".into(), payload)],
        &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
    );

    // Assert
    assert!(result.is_err(), "vector field descriptors must agree");
    assert_eq!(publication_artifacts(&midge), artifacts_before);
    assert_eq!(object_id_counter(&midge), object_id_counter_before);
    assert_eq!(
        publication_table_snapshot(&midge, table, "row", index_name),
        table_before
    );
}

#[test]
fn should_reject_vector_publication_when_sql_metadata_has_a_non_vector_kind_before_staging() {
    // Arrange
    let table = "descriptor_kind_mismatch";
    let index_name = "descriptor_kind_idx";
    let (midge, vector, payload) = vector_fixture(table);
    let metadata = vector_sql_index_metadata(table, index_name, "embedding", IndexKind::Scalar);
    let table_before = publication_table_snapshot(&midge, table, "row", index_name);
    let artifacts_before = publication_artifacts(&midge);
    let object_id_counter_before = object_id_counter(&midge);
    assert_eq!(artifacts_before.journals, []);
    assert_eq!(artifacts_before.staging, []);
    assert_eq!(artifacts_before.applied_markers, []);

    // Act
    let result = midge.publish_vector_index_with_backfill(
        &vector,
        Some(&metadata),
        vec![("row".into(), payload)],
        &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
    );

    // Assert
    assert!(result.is_err(), "SQL metadata must describe a vector index");
    assert_eq!(publication_artifacts(&midge), artifacts_before);
    assert_eq!(object_id_counter(&midge), object_id_counter_before);
    assert_eq!(
        publication_table_snapshot(&midge, table, "row", index_name),
        table_before
    );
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
    tx.commit(midge.write_options_buffered())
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
    tx.commit(midge.write_options_buffered())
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
            &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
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

struct StaleVectorJournal {
    key: Vec<u8>,
    bytes: Vec<u8>,
    publication_id: String,
    index_name: String,
    relation_id: u64,
    target_generation: u64,
    remaining_staging: (Vec<u8>, Vec<u8>),
}

struct StaleVectorReplacement {
    relation_id: u64,
    payload: serde_json::Value,
    snapshot: PublicationTableSnapshot,
    staging_prefix: Vec<u8>,
}

fn prepare_stale_vector_journal(
    midge: &Midge,
    vector: &VectorIndexRecord,
    payload: serde_json::Value,
    table: &str,
) -> StaleVectorJournal {
    let second_payload = serde_json::json!({
        "body": "second staged row",
        "embedding": [0.0, 1.0],
    });
    crate::adapter::set_index_publication_failure_point(true);
    let result = midge.publish_vector_index_with_backfill(
        vector,
        None,
        vec![
            ("row".into(), payload),
            ("staged_only".into(), second_payload),
        ],
        &DocumentWriteBatchOptions::buffered(midge.write_options_buffered()),
    );
    crate::adapter::set_index_publication_failure_point(false);
    assert!(result.is_err(), "leave a durable vector publication");

    let records = midge
        .scan_database_families(&Midge::index_publication_prefix())
        .expect("read prepared vector journal");
    let [(journal_key, raw)] = records.as_slice() else {
        panic!("one prepared vector journal expected")
    };
    let mut publication: PendingIndexPublication =
        serde_json::from_slice(raw).expect("decode prepared vector journal");
    let publication_id = serde_json::from_slice::<serde_json::Value>(raw)
        .expect("decode publication identity")
        .get("vector_backfill")
        .and_then(|value| value.get("publication_id"))
        .and_then(serde_json::Value::as_str)
        .expect("publication id")
        .to_owned();
    let relation_id = midge
        .collection_metadata(table)
        .expect("read original relation")
        .expect("original collection")
        .storage_id;
    assert_ne!(relation_id, 0);
    publication.index.set_storage_ids(relation_id, relation_id);
    let bytes = serde_json::to_vec(&publication).expect("encode known-owner journal");
    let staging_prefix =
        crate::adapter::key_encoding::vector_backfill_row_prefix(Some(&publication_id));
    let staged = midge
        .scan_database_families(&staging_prefix)
        .expect("read prepared staging rows");
    assert_eq!(staged.len(), 2);

    StaleVectorJournal {
        key: journal_key.clone(),
        bytes,
        publication_id,
        index_name: publication.index.name.clone(),
        relation_id,
        target_generation: publication.target_generation,
        remaining_staging: staged[1].clone(),
    }
}

fn replace_vector_relation(
    midge: &Midge,
    table: &str,
    journal: &StaleVectorJournal,
) -> (u64, serde_json::Value) {
    let schema = midge.collection_schema(table).expect("original schema");
    let mut tx = midge
        .begin_data_rw_tx_for(table)
        .expect("hold journal for replacement");
    tx.delete(journal.key.clone()).expect("hold stale journal");
    tx.commit(midge.write_options_buffered())
        .expect("persist held journal");
    midge
        .drop_collection(table)
        .expect("drop original relation");
    midge
        .create_collection(table, schema)
        .expect("recreate same collection name");
    let relation_id = midge
        .collection_metadata(table)
        .expect("read replacement relation")
        .expect("replacement collection")
        .storage_id;
    assert_ne!(journal.relation_id, relation_id);
    let payload = serde_json::json!({"body":"replacement"});
    midge
        .put_document(table, Some("sentinel".into()), payload.clone())
        .expect("seed replacement relation");
    assert_eq!(
        midge
            .collection_generation(table)
            .expect("replacement generation"),
        journal.target_generation,
        "replacement deliberately reuses the stale journal generation"
    );
    (relation_id, payload)
}

fn restore_partial_stale_artifacts(
    midge: &Midge,
    table: &str,
    journal: &StaleVectorJournal,
) -> Vec<u8> {
    let staging_prefix =
        crate::adapter::key_encoding::vector_backfill_row_prefix(Some(&journal.publication_id));
    let existing_staging = midge
        .scan_database_families(&staging_prefix)
        .expect("read remaining private artifacts");
    let marker_key =
        crate::adapter::key_encoding::vector_backfill_applied_key(&journal.publication_id);
    let mut tx = midge
        .begin_data_rw_tx_for(table)
        .expect("restore stale publication artifacts");
    for (key, _) in existing_staging {
        tx.delete(key).expect("normalize partial staging set");
    }
    tx.delete(marker_key.clone())
        .expect("normalize applied marker");
    tx.put(
        journal.remaining_staging.0.clone(),
        journal.remaining_staging.1.clone(),
        None,
    )
    .expect("retain one staged row");
    tx.put(
        marker_key.clone(),
        journal.publication_id.as_bytes().to_vec(),
        None,
    )
    .expect("restore applied marker");
    tx.put(journal.key.clone(), journal.bytes.clone(), None)
        .expect("restore stale journal");
    tx.commit(midge.write_options_buffered())
        .expect("persist partial stale publication");

    assert_eq!(
        midge
            .scan_database_families(&staging_prefix)
            .expect("inspect partial staging"),
        vec![journal.remaining_staging.clone()]
    );
    assert_eq!(
        midge
            .scan_database_families(&Midge::index_publication_prefix())
            .expect("inspect stale journal"),
        vec![(journal.key.clone(), journal.bytes.clone())]
    );
    assert_eq!(
        midge
            .scan_database_families(&crate::adapter::key_encoding::vector_backfill_applied_prefix())
            .expect("inspect applied marker"),
        vec![(marker_key, journal.publication_id.as_bytes().to_vec())]
    );
    staging_prefix
}

fn replace_relation_with_partial_stale_artifacts(
    midge: &Midge,
    table: &str,
    journal: &StaleVectorJournal,
) -> StaleVectorReplacement {
    let (relation_id, payload) = replace_vector_relation(midge, table, journal);
    let staging_prefix = restore_partial_stale_artifacts(midge, table, journal);
    assert!(midge
        .get_document(table, "row")
        .expect("inspect replacement backfill row")
        .is_none());
    assert!(midge
        .get_document(table, "staged_only")
        .expect("inspect replacement staged-only row")
        .is_none());

    StaleVectorReplacement {
        relation_id,
        payload,
        snapshot: publication_table_snapshot(midge, table, "sentinel", &journal.index_name),
        staging_prefix,
    }
}

fn assert_stale_vector_retirement_preserved_replacement(
    midge: &Midge,
    table: &str,
    journal: &StaleVectorJournal,
    replacement: &StaleVectorReplacement,
) {
    assert_eq!(
        midge
            .scan_database_families(&Midge::index_publication_prefix())
            .expect("read journals after retirement"),
        []
    );
    assert_eq!(
        midge
            .scan_database_families(&replacement.staging_prefix)
            .expect("read staging after retirement"),
        []
    );
    assert_eq!(
        midge
            .scan_database_families(&crate::adapter::key_encoding::vector_backfill_applied_prefix())
            .expect("read markers after retirement"),
        []
    );
    assert_eq!(
        publication_table_snapshot(midge, table, "sentinel", &journal.index_name),
        replacement.snapshot
    );
    assert!(midge
        .get_document(table, "row")
        .expect("read replacement backfill row")
        .is_none());
    assert!(midge
        .get_document(table, "staged_only")
        .expect("read replacement staged-only row")
        .is_none());
    assert_eq!(
        midge
            .collection_metadata(table)
            .expect("read replacement identity")
            .expect("replacement table")
            .storage_id,
        replacement.relation_id
    );
    assert_eq!(
        midge
            .get_document(table, "sentinel")
            .expect("read preserved replacement row")
            .expect("replacement sentinel")
            .payload,
        replacement.payload
    );
}

#[test]
fn should_retire_a_stale_vector_publication_after_partial_staging_cleanup() {
    // Arrange
    let table = "stale_vector_retirement";
    let (midge, vector, payload) = vector_fixture(table);
    let journal = prepare_stale_vector_journal(&midge, &vector, payload, table);
    let replacement = replace_relation_with_partial_stale_artifacts(&midge, table, &journal);

    // Act
    let replay = midge.replay_pending_index_publications();

    // Assert
    replay.expect("retire only the stale publication's private artifacts");
    assert_stale_vector_retirement_preserved_replacement(&midge, table, &journal, &replacement);
}

#[test]
fn should_no_op_when_a_stale_vector_publication_was_already_retired() {
    // Arrange
    let table = "stale_vector_retirement_retry";
    let (midge, vector, payload) = vector_fixture(table);
    let journal = prepare_stale_vector_journal(&midge, &vector, payload, table);
    let replacement = replace_relation_with_partial_stale_artifacts(&midge, table, &journal);
    midge
        .replay_pending_index_publications()
        .expect("complete the prior retirement attempt");
    assert_stale_vector_retirement_preserved_replacement(&midge, table, &journal, &replacement);
    let artifacts_before = publication_artifacts(&midge);

    // Act
    let replay = midge.replay_pending_index_publications();

    // Assert
    replay.expect("repeat retirement is an idempotent no-op");
    assert_eq!(publication_artifacts(&midge), artifacts_before);
    assert_stale_vector_retirement_preserved_replacement(&midge, table, &journal, &replacement);
}
