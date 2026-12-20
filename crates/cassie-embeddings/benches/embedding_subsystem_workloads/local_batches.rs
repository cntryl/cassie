use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{self, OperationUnit};
use cassie_core::request::RequestCancellation;
use cassie_embeddings::local::{LocalProvider, LocalProviderConfig};
use cassie_embeddings::{Embedding, EmbeddingProvider, Interruption};

use super::{oracles, subsystem_case};

#[path = "../local_embedding_kernel/reference.rs"]
mod reference;

const MODEL: &str = "cassie-benchmark-local-v1";

struct Config {
    scale: &'static str,
    dimensions: usize,
    documents: usize,
    invocations: usize,
    lengths: &'static [usize],
    controlled: bool,
}

pub(super) fn run(runner: &mut stress::CassieStressRunner) {
    for config in [
        Config {
            scale: "8x17-mixed",
            dimensions: 17,
            documents: 8,
            invocations: 32,
            lengths: &[0, 1, 12, 39, 55, 64, 193, 421],
            controlled: false,
        },
        Config {
            scale: "64x768-long",
            dimensions: 768,
            documents: 64,
            invocations: 4,
            lengths: &[1_024, 2_048, 4_096, 8_192],
            controlled: false,
        },
        Config {
            scale: "16x384-controlled",
            dimensions: 384,
            documents: 16,
            invocations: 16,
            lengths: &[21, 61, 205, 1_024],
            controlled: true,
        },
    ] {
        run_case(runner, &config);
    }
}

fn run_case(runner: &mut stress::CassieStressRunner, config: &Config) {
    let case = subsystem_case(
        "local_document_embedding_batch",
        config.scale,
        config.documents,
        OperationUnit::Document,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let setup = Instant::now();
    let inputs = (0..config.documents)
        .map(|ordinal| document(ordinal, config.lengths[ordinal % config.lengths.len()]))
        .collect::<Vec<_>>();
    let provider = LocalProvider::with_config(LocalProviderConfig {
        model: MODEL.to_owned(),
        dimensions: config.dimensions,
    })
    .expect("local batch provider config");
    let cancellation = RequestCancellation::new();
    let embed = || {
        let documents = if config.controlled {
            provider
                .embed_documents_with_interruption(&inputs, Interruption::new(None, &cancellation))
        } else {
            provider.embed_documents(&inputs)
        };
        documents.expect("local batch embedding")
    };
    should_match_document_vectors(&inputs, config.dimensions, embed);
    let min_length = inputs.iter().map(String::len).min().expect("batch inputs");
    let max_length = inputs.iter().map(String::len).max().expect("batch inputs");
    runner.measure_counted_batch(
        case.parameter("documents_per_batch", config.documents.to_string())
            .parameter("dimensions", config.dimensions.to_string())
            .parameter("input_min_bytes", min_length.to_string())
            .parameter("input_max_bytes", max_length.to_string())
            .parameter("controlled", config.controlled.to_string())
            .parameter("operations_per_invocation", config.documents.to_string())
            .parameter(
                "result_cardinality_per_invocation",
                config.documents.to_string(),
            )
            .metadata(
                "setup_time_ns",
                setup.elapsed().as_nanos().max(1).to_string(),
            ),
        config.invocations,
        || {
            let embeddings = black_box(embed());
            assert_eq!(embeddings.len(), config.documents);
            u64::try_from(embeddings.len()).expect("local batch count fits u64")
        },
    );
}

fn document(ordinal: usize, minimum_bytes: usize) -> String {
    if minimum_bytes == 0 {
        return String::new();
    }
    if minimum_bytes == 1 {
        return "x".to_owned();
    }
    let mut text = format!("Café projection #{ordinal} ");
    while text.len() < minimum_bytes {
        text.push_str("account changes and durable read models. ");
    }
    text
}

fn should_match_document_vectors(
    inputs: &[String],
    dimensions: usize,
    embed: impl FnOnce() -> Vec<Embedding>,
) {
    // Arrange
    let expected = inputs
        .iter()
        .map(|input| reference::coordinates(MODEL, "document", input, dimensions))
        .collect::<Vec<_>>();

    // Act
    let documents = embed();

    // Assert
    oracles::should_preserve_vector_bits(&documents, &expected);
    assert!(documents
        .windows(2)
        .all(|pair| pair[0].values != pair[1].values));
    for embedding in &documents {
        let squared_norm = embedding
            .values
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>();
        assert!((squared_norm - 1.0).abs() < 1e-5);
    }
}
