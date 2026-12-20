use cassie::catalog::IndexKind;
use cassie::types::{DataType, Value};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::QueryResult;

use super::{
    Fixture, FIXTURE_ROWS, INDEX, MATCHES, PROJECTION, SEGMENT_ROWS, SLOT_THRESHOLD, TABLE,
};

pub(super) fn should_publish_exact_alp_chunks(fixture: &Fixture) -> usize {
    // Arrange
    let expected_generation = fixture.generation();
    let expected_segments = FIXTURE_ROWS / SEGMENT_ROWS;

    // Act
    let index = fixture
        .cassie
        .midge
        .get_index(TABLE, INDEX)
        .expect("read the compiled column index")
        .expect("column index is published");
    let manifest = fixture
        .cassie
        .midge
        .get_column_batch_metadata(TABLE, INDEX)
        .expect("decode the column index manifest")
        .expect("column index manifest is published");

    // Assert
    assert_eq!(index.kind, IndexKind::Column);
    assert_eq!(manifest.built_generation, expected_generation);
    assert_eq!(manifest.source_row_count, FIXTURE_ROWS);
    assert_eq!(manifest.segment_size, SEGMENT_ROWS);
    assert_eq!(manifest.fields, ["slot", "score"]);
    assert_eq!(manifest.segments.len(), expected_segments);
    let mut total_encoded = 0;
    for (ordinal, segment) in manifest.segments.iter().enumerate() {
        let start = ordinal * SEGMENT_ROWS;
        assert_eq!(segment.row_count, SEGMENT_ROWS);
        assert_eq!(segment.row_id_start, Some(super::row_id(start)));
        let end = start + SEGMENT_ROWS;
        let expected_end = (end < FIXTURE_ROWS).then(|| super::row_id(end));
        assert_eq!(segment.row_id_end, expected_end);
        let score = &segment.field_chunks["score"];
        assert_eq!(score.codec_name, "alp");
        assert_eq!(score.logical_type, "float64");
        assert_eq!(score.value_count, SEGMENT_ROWS);
        let nulls = (start..start + SEGMENT_ROWS)
            .filter(|index| index.is_multiple_of(17))
            .count();
        assert_eq!(score.null_count, nulls);
        assert!(score.encoded_len < score.decoded_len);
        total_encoded += score.encoded_len;
    }
    total_encoded
}

pub(super) fn should_project_nullable_scores_from_the_published_index(fixture: &Fixture) {
    // Arrange
    let mut expected = (0..FIXTURE_ROWS)
        .filter(|index| index % SEGMENT_ROWS >= SLOT_THRESHOLD)
        .map(|index| {
            let order = i32::try_from(index).expect("source ordinal fits i32");
            (!index.is_multiple_of(17)).then(|| ((f64::from(order) - 50_000.0) / 4.0).to_bits())
        })
        .collect::<Vec<_>>();
    expected.sort_unstable();
    let before = fixture.cassie.runtime().snapshot();
    let generation = fixture.generation();

    // Act
    let result = fixture.query(PROJECTION);
    let after = fixture.cassie.runtime().snapshot();

    // Assert
    assert_eq!(expected.len(), MATCHES);
    assert!(expected.contains(&None));
    assert_projection_shape(&result);
    assert_eq!(result.columns()[0].name, "score");
    let mut actual = result
        .rows()
        .iter()
        .map(|row| score_bits(row))
        .collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, expected);
    assert_eq!(fixture.generation(), generation);
    assert_projection_work(&before, &after, 1);
}

fn score_bits(row: &[Value]) -> Option<u64> {
    match row {
        [Value::Float64(score)] => Some(score.to_bits()),
        [Value::Null] => None,
        _ => panic!("unexpected ALP projection row {row:?}"),
    }
}

pub(super) fn assert_projection_shape(result: &QueryResult) {
    assert_eq!(result.row_count(), MATCHES);
    assert_eq!(result.columns().len(), 1);
    assert_eq!(result.columns()[0].type_oid, DataType::Float.type_oid());
}

pub(super) fn assert_projection_work(
    before: &RuntimeMetricsSnapshot,
    after: &RuntimeMetricsSnapshot,
    calls: u64,
) {
    let before_batch = &before.column_batches;
    let after_batch = &after.column_batches;
    let segments = u64::try_from(FIXTURE_ROWS / SEGMENT_ROWS).expect("segment count fits u64");
    let rows = u64::try_from(MATCHES).expect("match count fits u64");
    let source = u64::try_from(FIXTURE_ROWS).expect("source count fits u64");
    assert_eq!(after_batch.scans - before_batch.scans, calls);
    assert_eq!(
        after_batch.segments_read - before_batch.segments_read,
        calls * segments
    );
    assert_eq!(
        after_batch.chunks_read - before_batch.chunks_read,
        calls * segments * 3
    );
    assert_eq!(
        after_batch.row_fetches_avoided - before_batch.row_fetches_avoided,
        calls * rows
    );
    assert_eq!(
        after_batch.predicate_values - before_batch.predicate_values,
        calls * source
    );
    assert_eq!(
        after_batch.selected_rows - before_batch.selected_rows,
        calls * rows
    );
    assert_eq!(
        after_batch.materialized_values - before_batch.materialized_values,
        calls * rows * 2
    );
    assert_eq!(after_batch.skipped_segments, before_batch.skipped_segments);
    assert_eq!(after_batch.fallback_scans, before_batch.fallback_scans);
    assert_eq!(after_batch.decode_fallbacks, before_batch.decode_fallbacks);
    assert_eq!(after_batch.row_blob_fetches, before_batch.row_blob_fetches);
    assert_eq!(
        after.execution_result_cache.hits,
        before.execution_result_cache.hits
    );
    assert_eq!(after.plan_cache.hits, before.plan_cache.hits);
}
