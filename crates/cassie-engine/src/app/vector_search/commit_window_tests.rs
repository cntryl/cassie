use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use crate::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig};
use crate::embeddings::{Embedding, EmbeddingError, EmbeddingProvider};
use crate::types::Value;

use super::Cassie;

#[derive(Debug)]
struct AxisProvider;

impl EmbeddingProvider for AxisProvider {
    fn provider_name(&self) -> &'static str {
        "local"
    }
    fn model_name(&self) -> &'static str {
        "commit-window"
    }
    fn dimensions(&self) -> usize {
        3
    }
    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Embedding>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|_| Embedding {
                values: vec![1.0, 0.0, 0.0],
            })
            .collect())
    }
}

const CACHE_THRESHOLD_ROWS: usize = 1024;

fn fixture() -> Cassie {
    let config = CassieRuntimeConfig {
        embeddings: EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
            model: "commit-window".into(),
            dimensions: 3,
        }),
        ..CassieRuntimeConfig::default()
    };
    let mut cassie = Cassie::new_in_memory_with_config(config).expect("in-memory Cassie");
    cassie.embedding_provider = Arc::new(AxisProvider);
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE EXTENSION IF NOT EXISTS vector VERSION '0.8.7'",
        "CREATE TABLE vectors (id TEXT, content TEXT, embedding VECTOR(3))",
        "CREATE INDEX commit_window ON vectors USING vector(embedding) \
         WITH (source_field = content, metric = l2, index_type = bruteforce)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("setup");
    }
    let documents = (0..CACHE_THRESHOLD_ROWS)
        .map(|index| {
            (
                Some(format!("seed-{index:04}")),
                serde_json::json!({"id": "seed", "content": "seed", "embedding": [0.0, 1.0, 0.0]}),
            )
        })
        .collect();
    cassie
        .midge
        .put_documents("vectors", documents)
        .expect("seed");
    let collection = cassie
        .catalog
        .get_schema("vectors")
        .expect("schema")
        .collection;
    let stats = cassie
        .midge
        .rebuild_cardinality_stats_for_collection(&collection)
        .expect("cardinality");
    cassie.catalog.set_cardinality_stats(&collection, stats);
    cassie
}

fn top_row_mentions(cassie: &Cassie, needle: &str) -> bool {
    let result = cassie
        .execute_vector_search("vectors", "embedding", "query", None, 1, 0)
        .expect("vector search");
    result.rows().iter().any(|row| {
        row.iter()
            .any(|value| matches!(value, Value::String(text) if text == needle))
    })
}

#[test]
fn should_not_serve_cached_vector_result_after_storage_commit_before_metadata_refresh() {
    // Arrange
    let cassie = Arc::new(fixture());
    assert!(
        !top_row_mentions(&cassie, "newcomer"),
        "seed result must not already contain the newcomer"
    );
    assert_eq!(
        cassie.vector_search_result_cache.lock().len(),
        1,
        "the first search must populate the vector result cache"
    );
    let (staged_tx, staged_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let writer = {
        let cassie = Arc::clone(&cassie);
        std::thread::spawn(move || {
            super::super::documents::commit_window_pause::arm(staged_tx, resume_rx);
            cassie.write_document_for_session(
                None,
                "vectors",
                Some("newcomer".to_owned()),
                serde_json::json!({"id": "newcomer", "content": "new", "embedding": [1.0, 0.0, 0.0]}),
                false,
                false,
            )
        })
    };
    staged_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("write reached the commit window");

    // Act
    let visible_in_commit_window = top_row_mentions(&cassie, "newcomer");
    resume_tx.send(()).expect("resume writer");
    writer.join().expect("writer thread").expect("write");
    let visible_after_refresh = top_row_mentions(&cassie, "newcomer");

    // Assert
    assert!(visible_after_refresh);
    assert!(visible_in_commit_window);
}
