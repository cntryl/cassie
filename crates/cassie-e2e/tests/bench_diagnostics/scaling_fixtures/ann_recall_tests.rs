use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie_test_support::support_sql::install_vector_extension;
use serde_json::json;

use super::ann_recall::{from_stored_rows, slot_limited_recall, Neighbor};
use super::workloads::{vector_top_k_ids, BenchContext};

const QUERY: [f32; 3] = [1.0, 0.0, 0.0];

#[test]
fn should_credit_disjoint_boundary_ties_from_stored_vectors() {
    // Arrange
    const TOP_K: usize = 20;
    // Two disjoint selections from the fixture's zero-distance positions.
    let ids = (0..2 * TOP_K)
        .map(|index| format!("doc-{}", index * 143))
        .collect::<Vec<_>>();
    let context = vector_fixture(ids.iter().map(|id| (id.clone(), QUERY)));
    let (exact, indexed) = ids.split_at(TOP_K);

    // Act
    let recall = from_stored_rows(&context, exact, indexed, &QUERY, TOP_K)
        .expect("both sets contain 20 distinct closest rows");

    // Assert
    assert_eq!(recall.at_k.to_bits(), 1.0_f64.to_bits());
    assert_eq!(recall.strict_id_at_k.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn should_reserve_cutoff_slots_for_the_strictly_closer_neighbors() {
    // Arrange
    let exact = neighbors([("closest", 0.0), ("tie-1", 1.0), ("tie-2", 1.0)]);
    let missed = neighbors([("tie-1", 1.0), ("tie-2", 1.0), ("tie-3", 1.0)]);

    // Act
    let recall = slot_limited_recall(&exact, &missed, 3).expect("score distinct results");

    // Assert
    assert!((recall - 2.0 / 3.0).abs() < f64::EPSILON);
}

#[test]
fn should_score_only_members_of_the_unique_top_k() {
    // Arrange
    const TOP_K: usize = 20;
    let ranked_ids = (0..=TOP_K)
        .map(|rank| format!("rank-{rank:02}"))
        .collect::<Vec<_>>();
    let context = vector_fixture(ranked_ids.iter().cloned().enumerate().map(|(rank, id)| {
        let distance = f32::from(u16::try_from(rank).expect("small fixture rank"));
        (id, [1.0, 0.0, distance])
    }));

    // Act
    let exact = vector_top_k_ids(&context);
    let full = from_stored_rows(&context, &exact, &exact, &QUERY, TOP_K).expect("complete top-k");
    let mut included_worse = exact.clone();
    included_worse[TOP_K - 1].clone_from(&ranked_ids[TOP_K]);
    let partial = from_stored_rows(&context, &exact, &included_worse, &QUERY, TOP_K)
        .expect("score distinct results");

    // Assert
    assert_eq!(exact, ranked_ids[..TOP_K]);
    assert_eq!(full.at_k.to_bits(), 1.0_f64.to_bits());
    assert_eq!(full.at_k.to_bits(), full.strict_id_at_k.to_bits());
    assert_eq!(partial.at_k.to_bits(), (19.0_f64 / 20.0).to_bits());
    assert_eq!(partial.at_k.to_bits(), partial.strict_id_at_k.to_bits());
}

#[test]
fn should_reject_duplicate_result_ids_before_scoring() {
    // Arrange
    let exact = neighbors([("closest", 0.0), ("tie-1", 1.0), ("tie-2", 1.0)]);
    let duplicates = neighbors([("closest", 0.0), ("tie-1", 1.0), ("tie-1", 1.0)]);

    // Act
    let duplicate_exact = slot_limited_recall(&duplicates, &exact, 3);
    let duplicate_indexed = slot_limited_recall(&exact, &duplicates, 3);

    // Assert
    assert_eq!(duplicate_exact, Err("duplicate exact ID"));
    assert_eq!(duplicate_indexed, Err("duplicate indexed ID"));
}

#[test]
fn should_reject_an_underfilled_candidate_set() {
    // Arrange
    let exact = neighbors([("closest", 0.0), ("tie-1", 1.0), ("tie-2", 1.0)]);

    // Act
    let recall = slot_limited_recall(&exact, &exact[..2], 3);

    // Assert
    assert_eq!(recall, Err("recall query returned unexpected cardinality"));
}

fn neighbors<const N: usize>(values: [(&str, f64); N]) -> [Neighbor<'_>; N] {
    values.map(|(id, distance)| Neighbor { id, distance })
}

fn vector_fixture(vectors: impl IntoIterator<Item = (String, [f32; 3])>) -> BenchContext {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("create vector fixture");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("start vector fixture");
    install_vector_extension(&context.cassie);
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (embedding VECTOR(3))",
            vec![],
        )
        .expect("declare the stored vectors");
    context
        .cassie
        .midge
        .put_documents(
            &context.collection,
            vectors
                .into_iter()
                .map(|(id, vector)| (Some(id), json!({"embedding": vector})))
                .collect(),
        )
        .expect("seed stored source vectors");
    context
}
