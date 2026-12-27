//! Ranked retrieval control for a term present in half the documents.

use cassie::types::Value;

const LIMIT: u32 = 10;

fn expected_id(rank: u32) -> String {
    format!("frequent-{:06}", rank * 2)
}

fn assert_ranked_rows(rows: &[Vec<Value>], documents: u32) {
    // Every matching document has the same length and one occurrence. With
    // avgdl = dl the BM25 length norm is one and the TF multiplier is one.
    let total = f64::from(documents);
    let frequency = total / 2.0;
    let expected_score = (1.0 + (total - frequency + 0.5) / (frequency + 0.5)).ln();
    assert_eq!(rows.len(), usize::try_from(LIMIT).expect("limit fits"));
    for (row, rank) in rows.iter().zip(0..LIMIT) {
        let [Value::String(id), Value::Float64(score)] = row.as_slice() else {
            panic!("expected document ID and BM25 score, got {row:?}");
        };
        assert_eq!(id, &expected_id(rank));
        assert!((score - expected_score).abs() < 1e-12, "score for {id}");
    }
}
