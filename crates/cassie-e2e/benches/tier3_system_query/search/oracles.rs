use cassie::types::Value;
use cassie_runtime::QueryResult;

pub(super) fn should_rank_only_eligible_documents_and_highlight_the_matching_positions(
    fixture_rows: u32,
    query: impl FnOnce() -> QueryResult,
) {
    // Arrange
    let expected_ids = (0..8).map(|ordinal| format!("search-{ordinal:06}"));
    let expected_snippet = "<mark>Alpha</mark> the <mark>beta</mark> <mark>CATALOG</mark>";
    // The four eight-row cohorts have analyzed lengths 3, 3, 3 and 4.
    // All other documents have one token. Alpha and beta occur in all
    // four cohorts, and catalog occurs in three of them.
    let documents = f64::from(fixture_rows);
    let average_length = (documents + 72.0) / documents;
    let expected_score = [32.0, 32.0, 24.0]
        .into_iter()
        .map(|frequency| {
            let idf = (1.0 + (documents - frequency + 0.5) / (frequency + 0.5)).ln();
            idf * 2.2 / (1.0 + 1.2 * (0.25 + 0.75 * 3.0 / average_length))
        })
        .sum::<f64>();

    // Act
    let result = query();

    // Assert
    assert_eq!(result.rows().len(), 8);
    for (row, expected_id) in result.rows().iter().zip(expected_ids) {
        let [Value::String(id), Value::String(snippet), Value::Float64(score)] = row.as_slice()
        else {
            panic!("expected document ID, BM25 score and snippet, got {row:?}");
        };
        assert_eq!(id, &expected_id);
        assert!((score - expected_score).abs() < 1e-12, "score for {id}");
        assert_eq!(snippet, expected_snippet);
    }
}

pub(super) fn should_score_row_expressions_by_the_fraction_of_matching_query_tokens(
    query: impl FnOnce() -> QueryResult,
) {
    // Arrange
    let expected = (0..32).zip(
        [2.0_f64 / 3.0, 2.0 / 3.0, 0.0, 1.0]
            .into_iter()
            .flat_map(|score| std::iter::repeat_n(score, 8)),
    );

    // Act
    let result = query();

    // Assert
    assert_eq!(result.rows().len(), 32);
    for (row, (ordinal, expected_score)) in result.rows().iter().zip(expected) {
        let [Value::String(id), Value::Float64(score)] = row.as_slice() else {
            panic!("expected document ID and token-match fraction, got {row:?}");
        };
        assert_eq!(id, &format!("search-{ordinal:06}"));
        assert_eq!(score.to_bits(), expected_score.to_bits(), "score for {id}");
    }
}
