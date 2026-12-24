//! Loading the catalog leaves published normalized vectors alone and rebuilds
//! only what an unfinished build left out (#2040).

use cassie::app::{Cassie, CassieSession};
use cassie::embeddings::NormalizedVectorRecord;
use cassie::types::Value;
use cassie_storage::adapter::{
    document_write_failure_point_test_guard, set_document_write_failure_point,
    set_vector_batch_size_for_tests, DocumentWriteFailurePoint, StorageFamily,
};

use super::support_sql as support;

const ROWS: usize = 5;
const NEAREST: &str = "SELECT id FROM vecs ORDER BY embedding <-> '[1,0,0]' LIMIT 1";

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn session(cassie: &Cassie, database: &str) -> CassieSession {
    cassie.create_session("root", Some(database.to_string()))
}

fn start(path: &str) -> Cassie {
    let cassie = support::new_local_cassie(path).expect("open Cassie");
    cassie.startup().expect("startup");
    cassie
}

/// A table with a vector column, `ROWS` rows and an HNSW index.
fn seed(cassie: &Cassie, session: &CassieSession) {
    for sql in [
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE vecs (id INT PRIMARY KEY, embedding VECTOR(3))",
        "INSERT INTO vecs VALUES (1, '[1,0,0]'), (2, '[0,1,0]'), (3, '[0,0,1]'), \
         (4, '[1,1,0]'), (5, '[0,1,1]')",
        "CREATE INDEX vecs_hnsw ON vecs USING hnsw (embedding vector_l2_ops)",
    ] {
        let _ = run(cassie, session, sql);
    }
}

fn collection(cassie: &Cassie) -> String {
    support::canonical_test_collection(cassie, "vecs")
}

fn records(cassie: &Cassie) -> Vec<NormalizedVectorRecord> {
    cassie
        .midge
        .list_normalized_vectors(&collection(cassie), "embedding")
        .expect("normalized vectors")
}

#[test]
fn should_rewrite_no_vector_record_on_restart_after_a_row_update() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("vector-reload-after-update");
    let cassie = start(&path);
    let postgres = session(&cassie, "postgres");
    seed(&cassie, &postgres);
    let _ = run(
        &cassie,
        &postgres,
        "UPDATE vecs SET embedding = '[2,0,0]' WHERE id = 1",
    );
    let before = records(&cassie);
    drop(cassie);

    // Act
    let cassie = start(&path);

    // Assert
    assert_eq!(before.len(), ROWS);
    assert_eq!(records(&cassie), before);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_read_no_row_on_restart_given_published_vectors() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("vector-reload-reads-no-row");
    let cassie = start(&path);
    seed(&cassie, &session(&cassie, "postgres"));
    drop(cassie);
    let cassie = start(&path);
    let row_prefix = cassie
        .midge
        .row_store_prefixes_for_diagnostics(&collection(&cassie))
        .expect("row prefixes")
        .remove(0);
    let (row_key, _) = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &row_prefix)
        .expect("scan rows")
        .remove(0);
    cassie
        .midge
        .raw_put(StorageFamily::Data, &row_key, &[0xff, 0xff])
        .expect("make one row unreadable");
    drop(cassie);

    // Act
    let cassie = support::new_local_cassie(&path).expect("open Cassie");
    let started = cassie.startup();

    // Assert
    assert!(started.is_ok(), "startup read the rows: {started:?}");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rename_a_schema_beside_vector_indexes_of_two_databases() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("memory instance");
    cassie.startup().expect("startup");
    let postgres = session(&cassie, "postgres");
    let _ = run(&cassie, &postgres, "CREATE DATABASE analytics");
    let analytics = session(&cassie, "analytics");
    seed(&cassie, &analytics);
    seed(&cassie, &postgres);
    for sql in [
        "CREATE SCHEMA app",
        "CREATE TABLE app.items (id INT, embedding VECTOR(3))",
        "INSERT INTO app.items VALUES (7, '[1,0,0]')",
        "CREATE INDEX items_hnsw ON app.items USING hnsw (embedding vector_l2_ops)",
    ] {
        let _ = run(&cassie, &postgres, sql);
    }

    // Act
    let renamed = cassie.execute_sql(&postgres, "ALTER SCHEMA app RENAME TO app2", vec![]);

    // Assert
    assert!(renamed.is_ok(), "rename refused: {renamed:?}");
    assert_eq!(
        run(
            &cassie,
            &postgres,
            "SELECT id FROM app2.items ORDER BY embedding <-> '[1,0,0]' LIMIT 1"
        ),
        vec![vec![Value::Int64(7)]]
    );
    assert_eq!(
        run(&cassie, &analytics, NEAREST),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn should_publish_vectors_on_restart_after_an_interrupted_rebuild() {
    // Arrange
    let _failure_points = document_write_failure_point_test_guard();
    support::use_local_storage();
    let path = support::data_dir("vector-reload-interrupted");
    let cassie = start(&path);
    let postgres = session(&cassie, "postgres");
    seed(&cassie, &postgres);
    let index = cassie
        .midge
        .get_vector_index(&collection(&cassie), "embedding")
        .expect("read index")
        .expect("index");
    // Records to write make the rebuild unpublish the index before it starts.
    support::clear_normalized_sidecars(&cassie, &collection(&cassie), "embedding");
    set_vector_batch_size_for_tests(Some(2));
    set_document_write_failure_point(Some(DocumentWriteFailurePoint::VectorState));
    let interrupted = cassie.midge.put_vector_index(index);
    set_document_write_failure_point(None);
    set_vector_batch_size_for_tests(None);
    // Without a published build only the row written last has a current record.
    let _ = run(
        &cassie,
        &postgres,
        "UPDATE vecs SET embedding = '[2,0,0]' WHERE id = 1",
    );
    let unpublished = records(&cassie).len();
    drop(cassie);

    // Act
    let cassie = start(&path);

    // Assert
    assert!(interrupted.is_err(), "the rebuild was not interrupted");
    assert!(unpublished < ROWS, "the build stayed published");
    assert_eq!(records(&cassie).len(), ROWS);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
