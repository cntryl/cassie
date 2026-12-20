use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_embeddings::local::{LocalProvider, LocalProviderConfig};
use cassie_embeddings::EmbeddingProvider;

mod local_embedding_kernel;

const DIMENSIONS: usize = 768;
const BATCH_SIZE: u64 = 32;
const INPUTS: [&str; 8] = [
    "event sourced read models",
    "durable projection updates",
    "postgres wire query planning",
    "deterministic local embeddings",
    "bounded request memory",
    "hybrid text vector search",
    "single node database",
    "checkpoint recovery evidence",
];

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_local_embedding",
    );
    let case = stress::StressCase::new("local_query_embedding", "768-dimensions")
        .parameter("dimensions", DIMENSIONS.to_string())
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_local_embedding/768-dimensions",
            ),
            stress::OperationUnit::Document,
        );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let provider = provider();
        should_produce_unit_length_query_vectors(&provider);
        runner.measure_micro_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            BATCH_SIZE,
            || {
                let mut dimensions = 0_usize;
                for position in 0..BATCH_SIZE {
                    let position = usize::try_from(position).expect("position fits usize");
                    let embedding = provider
                        .embed_query(INPUTS[position % INPUTS.len()])
                        .expect("local query embedding should succeed");
                    assert_eq!(embedding.values.len(), DIMENSIONS);
                    dimensions += embedding.values.len();
                    std::hint::black_box(embedding);
                }
                std::hint::black_box(dimensions);
                BATCH_SIZE
            },
        );
    }
    local_embedding_kernel::run(&mut runner);
    runner.finish();
}

fn provider() -> LocalProvider {
    LocalProvider::with_config(LocalProviderConfig {
        model: "cassie-benchmark-local-v1".to_owned(),
        dimensions: DIMENSIONS,
    })
    .expect("benchmark local provider config")
}

fn should_produce_unit_length_query_vectors(provider: &LocalProvider) {
    // Arrange
    for input in INPUTS {
        // Act
        let query = provider.embed_query(input).expect("local query");
        let norm_squared = query
            .values
            .iter()
            .map(|&value| f64::from(value).powi(2))
            .sum::<f64>();
        // Assert
        assert_eq!(query.values.len(), DIMENSIONS);
        assert!((norm_squared - 1.0).abs() < 1e-5);
    }
}
