use super::sql_ann_metric_recall::modular_corpus;
use super::sql_ann_metrics::{counter, oracle, ranking_sql, seed_rows, Metric};
use super::support_read_equivalence::{sql, with_fixture};
use cassie::types::Value;

const OPTIONS: &str = "index_type = hnsw, m = 16, ef_construction = 64, ef_search = 40";
const METRICS: [Metric; 3] = [Metric::L2, Metric::Cosine, Metric::Dot];

/// Rows read in full and graph nodes kept by the search of one query.
fn work_of_a_query(rows: usize, limit: usize) -> (u64, u64) {
    let mut work = (0, 0);
    with_fixture("hnsw_rows_read", |cassie, session| {
        let corpus = modular_corpus(rows);
        seed_rows(cassie, session, "docs", (Metric::L2, OPTIONS), &corpus);
        let query = ranking_sql(
            "docs",
            Metric::L2,
            &[0.313, -0.171, 0.529],
            &format!("LIMIT {limit}"),
        );
        let count = || {
            (
                counter(cassie, "hnsw_exact_reranks_total"),
                counter(cassie, "candidate_count_total"),
            )
        };
        let before = count();

        let result = sql(cassie, session, &query);

        let after = count();
        assert_eq!(result.rows().len(), limit);
        assert_eq!(counter(cassie, "hnsw_executions"), 1);
        work = (after.0 - before.0, after.1 - before.1);
    });
    work
}

#[test]
fn should_read_as_many_rows_as_the_limit_asks_for() {
    // Arrange
    let limits = [9, 10, 100];

    // Act
    let read = limits.map(|limit| work_of_a_query(1_024, limit).0);

    // Assert
    assert_eq!(read, [9, 10, 100]);
}

#[test]
fn should_widen_the_graph_search_evenly_with_the_limit() {
    // Arrange
    let limits = [1, 9, 10, 15];

    // Act
    let kept = limits.map(|limit| work_of_a_query(1_024, limit).1);

    // Assert
    assert_eq!(kept, [64, 576, 640, 960]);
}

/// Six rows for each triple: its permutations. Each has the same length and the
/// same distance to a query on the diagonal, but another normalized vector.
fn permuted_triples() -> Vec<(String, [f32; 3])> {
    let triples = [
        [1.0, 2.0, 4.0],
        [3.0, 5.0, 7.0],
        [2.0, 9.0, 11.0],
        [6.0, 7.0, 13.0],
        [1.0, 8.0, 17.0],
    ];
    let mut rows = Vec::new();
    for [a, b, c] in triples {
        for vector in [
            [a, b, c],
            [b, c, a],
            [c, a, b],
            [a, c, b],
            [c, b, a],
            [b, a, c],
        ] {
            // Names that do not follow the order of the insertion.
            rows.push((format!("row-{:02}", rows.len() * 7 % 30), vector));
        }
    }
    rows
}

#[test]
fn should_keep_the_exact_order_of_tied_rows_at_each_limit() {
    // Arrange
    let corpus = permuted_triples();
    let query = [3.0, 3.0, 3.0];

    for metric in METRICS {
        with_fixture("hnsw_tied_rows", |cassie, session| {
            seed_rows(cassie, session, "docs", (metric, OPTIONS), &corpus);
            let expected = oracle(metric, &query, false, &corpus)
                .into_iter()
                .map(|(label, _)| Value::String(label))
                .collect::<Vec<_>>();
            for limit in 1..=corpus.len() {
                // Act
                let result = sql(
                    cassie,
                    session,
                    &ranking_sql("docs", metric, &query, &format!("LIMIT {limit}")),
                );

                // Assert
                let found = result
                    .rows()
                    .iter()
                    .map(|row| row[0].clone())
                    .collect::<Vec<_>>();
                assert_eq!(found, expected[..limit], "{} LIMIT {limit}", metric.name());
            }
            assert_eq!(counter(cassie, "hnsw_executions"), 30);
            assert_eq!(counter(cassie, "hnsw_fallbacks"), 0);
        });
    }
}
