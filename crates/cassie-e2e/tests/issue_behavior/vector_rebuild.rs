//! The rebuild of an HNSW graph of an earlier version when the server starts. Both defects were
//! found in the review of #2625.

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::embeddings::VectorIndexState;
use cassie::types::Value;
use cassie_storage::adapter::{
    document_write_failure_point_test_guard, set_document_write_failure_point,
    set_vector_batch_size_for_tests, DocumentWriteFailurePoint,
};

const ROWS: usize = 40;

/// A server directory that is removed at the end of the test.
struct Directory(String);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Directory {
    fn open(&self, memory_budget: Option<usize>) -> Cassie {
        let mut config =
            crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        if let Some(bytes) = memory_budget {
            config.limits.query_memory_budget_bytes = bytes;
        }
        Cassie::new_with_data_dir_and_config(&self.0, config).expect("open the directory")
    }

    /// Stores a table whose graph has the version before the current one and no links.
    fn with_old_graph(label: &str, version: u32) -> Self {
        let directory = Self(crate::support_sql::data_dir(label));
        let cassie = directory.open(None);
        cassie.startup().expect("first start");
        rows(&cassie, "CREATE EXTENSION vector");
        rows(&cassie, "CREATE TABLE t (id INT PRIMARY KEY, e VECTOR(3))");
        for id in 0..ROWS {
            rows(
                &cassie,
                &format!("INSERT INTO t VALUES ({id}, '[{id},{},1]')", id * 7 % 11),
            );
        }
        rows(
            &cassie,
            "CREATE INDEX t_e ON t USING hnsw (e vector_l2_ops)",
        );
        let index = cassie.midge.get_vector_index(&table(), "e");
        let mut graph = index
            .expect("read the index")
            .and_then(|index| index.metadata.hnsw_graph)
            .expect("graph of the index");
        graph.version = version;
        for node in &mut graph.nodes {
            node.layers[0].clear();
        }
        let state = VectorIndexState {
            built_generation: 0,
            hnsw_graph: Some(graph),
            ivfflat_training: None,
        };
        cassie
            .midge
            .put_vector_index_state(&table(), "e", state)
            .expect("store the old graph");
        directory
    }
}

fn table() -> String {
    cassie::catalog::canonical_relation_name("postgres", "public", "t")
}

fn rows(cassie: &Cassie, sql: &str) -> Vec<Vec<Value>> {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// The searches that used the index, after one search.
fn index_searches(cassie: &Cassie) -> Option<u64> {
    rows(
        cassie,
        "SELECT id, e <-> '[1,0,0]' AS distance FROM t ORDER BY distance LIMIT 3",
    );
    cassie.metrics()["vector"]["hnsw_executions"].as_u64()
}

/// The first start removes the old graph, and nothing tells the next one that the new graph is
/// missing. Every search then reads all rows until somebody writes to the table.
#[test]
fn should_finish_an_interrupted_graph_rebuild_at_the_next_start() {
    // Arrange
    let _guard = document_write_failure_point_test_guard();
    let directory = Directory::with_old_graph("vector_rebuild_interrupted", 2);
    {
        let interrupted = directory.open(None);
        set_vector_batch_size_for_tests(Some(8));
        set_document_write_failure_point(Some(DocumentWriteFailurePoint::VectorState));
        let _outcome = interrupted.startup();
        set_document_write_failure_point(None);
        set_vector_batch_size_for_tests(None);
    }

    // Act
    let restarted = directory.open(None);
    restarted.startup().expect("next start");

    // Assert
    assert_eq!(
        index_searches(&restarted),
        Some(1),
        "{}",
        restarted.metrics()["vector"]["last_fallback_reason"]
    );
}

/// An `IVFFlat` index that does not fit is left unused and listed as maintenance debt. The HNSW
/// rebuild takes the memory anyway.
#[test]
fn should_keep_a_graph_rebuild_within_the_query_memory_budget() {
    // Arrange
    let directory = Directory::with_old_graph("vector_rebuild_budget", 1);

    // Act
    let restarted = directory.open(Some(1_024));
    restarted.startup().expect("start with little memory");

    // Assert
    let graph = restarted
        .midge
        .get_vector_index(&table(), "e")
        .expect("read the index")
        .and_then(|index| index.metadata.hnsw_graph);
    assert!(
        graph.is_none_or(|graph| graph.version == 1),
        "{ROWS} vectors were rebuilt within 1,024 bytes"
    );
    drop(restarted);
    let recovered = directory.open(None);
    recovered.startup().expect("retry with adequate memory");
    assert_eq!(index_searches(&recovered), Some(1));
}
