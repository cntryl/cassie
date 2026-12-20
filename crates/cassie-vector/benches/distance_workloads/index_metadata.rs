use std::collections::BTreeMap;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::index_options::normalize_vector_index_options;
use cassie_vector::normalized_vector_source_fingerprint;
use cassie_vector::source_fingerprint::{
    normalized_vector_record_fingerprint, OrderedVectorFingerprint,
};
use cassie_vector::types::{
    DistanceMetric, HnswIndexOptions, IvfFlatIndexOptions, NormalizedVectorRecord, VectorIndexType,
};

use super::{kernel, measure, measure_varied};

fn record(
    id: &str,
    metric: DistanceMetric,
    magnitude: f64,
    values: [f32; 3],
) -> NormalizedVectorRecord {
    NormalizedVectorRecord {
        collection: "documents".to_owned(),
        field: "embedding".to_owned(),
        id: id.to_owned(),
        built_generation: 7,
        dimensions: values.len(),
        metric,
        normalization_version: NormalizedVectorRecord::CURRENT_NORMALIZATION_VERSION,
        payload_available: true,
        magnitude,
        values: values.to_vec(),
    }
}

fn sources() -> [NormalizedVectorRecord; 2] {
    [
        record("z", DistanceMetric::L2, 1.0, [0.0, 1.0, -0.0]),
        record("a", DistanceMetric::Cosine, 4.0, [1.0, -0.0, 0.0]),
    ]
}

fn should_preserve_source_revision_token(records: &[NormalizedVectorRecord; 2], actual: u64) {
    // Arrange
    // Fixed storage-compatibility token for the independently encoded v1 records.
    let expected = 0x7cf3_1d78_300b_4176;
    let mut ordered = OrderedVectorFingerprint::new(records.len());

    // Act
    ordered.push(&records[1]);
    ordered.push(&records[0]);

    // Assert
    assert_eq!(actual, expected);
    assert_eq!(ordered.finish(), expected);
}

fn measure_fingerprints(runner: &mut CassieStressRunner) {
    measure(
        runner,
        kernel("vector_source_fingerprint", OperationUnit::Key)
            .parameter("records_per_source", "2"),
        2048,
        sources,
        |records| normalized_vector_source_fingerprint(records),
        should_preserve_source_revision_token,
    );
    measure_varied(
        runner,
        kernel("vector_record_fingerprint", OperationUnit::Key),
        512,
        || {
            // Fixed revision tokens for records with the same unit direction
            // and distinct original magnitudes from one through eight.
            let tokens = [
                0x4012_03fd_3c69_b927,
                0x27b7_29d3_3d8e_fd86,
                0xc76d_e7ba_2002_84ce,
                0x4fc8_3780_3a47_ad16,
                0x6f86_6ea9_ab1e_b9fa,
                0x430b_2f0a_01c3_4cde,
                0x0f3d_2c90_8d92_4142,
                0xcdd4_e2f0_507a_f0a6,
            ];
            std::array::from_fn(|variant| {
                let magnitude =
                    f64::from(u32::try_from(variant + 1).expect("varied magnitude fits u32"));
                (
                    record("a", DistanceMetric::Cosine, magnitude, [1.0, -0.0, 0.0]),
                    tokens[variant],
                )
            })
        },
        |(row, _)| {
            normalized_vector_record_fingerprint(&row.id, row.metric, row.magnitude, &row.values)
        },
        |&(_, expected), actual| assert_eq!(actual, expected),
        std::convert::identity,
    );
}

fn options<const N: usize>(entries: [(&str, &str); N]) -> BTreeMap<String, String> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn measure_index_options(runner: &mut CassieStressRunner) {
    measure(
        runner,
        kernel("vector_index_options_hnsw", OperationUnit::Operation)
            .parameter("clone_options_per_call", "true"),
        512,
        || options([("index_type", " HNSW "), ("m", "24"), ("ef_search", " 96 ")]),
        |options| {
            let mut options = options.clone();
            let normalized = normalize_vector_index_options(&mut options).expect("HNSW options");
            (normalized, options)
        },
        |_, (normalized, stored)| {
            assert_eq!(normalized.index_type, VectorIndexType::Hnsw);
            assert_eq!(
                normalized.hnsw,
                Some(HnswIndexOptions {
                    version: 1,
                    m: 24,
                    ef_construction: 64,
                    ef_search: 96,
                })
            );
            assert!(normalized.ivfflat.is_none());
            assert_eq!(stored["index_type"], "hnsw");
            assert_eq!(stored["ef_construction"], "64");
            assert_eq!(stored["ef_search"], "96");
        },
    );
    measure(
        runner,
        kernel("vector_index_options_ivfflat", OperationUnit::Operation)
            .parameter("clone_options_per_call", "true"),
        512,
        || {
            options([
                ("index_type", " IVFFlat "),
                ("lists", "16"),
                ("probes", "4"),
            ])
        },
        |options| {
            let mut options = options.clone();
            let normalized = normalize_vector_index_options(&mut options).expect("IVFFlat options");
            (normalized, options)
        },
        |_, (normalized, stored)| {
            assert_eq!(normalized.index_type, VectorIndexType::IvfFlat);
            assert_eq!(
                normalized.ivfflat,
                Some(IvfFlatIndexOptions {
                    version: 1,
                    lists: 16,
                    probes: 4,
                    training_sample_size: 640,
                    training_seed: 1,
                })
            );
            assert!(normalized.hnsw.is_none());
            assert_eq!(stored["index_type"], "ivfflat");
            assert_eq!(stored["training_sample_size"], "640");
            assert_eq!(stored["training_seed"], "1");
        },
    );
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    measure_fingerprints(runner);
    measure_index_options(runner);
}
