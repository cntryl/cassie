use cassie_core::catalog::storage_metadata::compare_histogram_endpoints;

use super::{DocumentRef, FieldCardinalityStats, FieldHeavyHitter, FieldHistogramBucket};

const MAX_HISTOGRAM_BUCKETS: usize = 8;
const MAX_HEAVY_HITTERS: usize = 8;

pub(super) fn field_cardinality_stats(
    documents: &[DocumentRef],
    field: &str,
) -> FieldCardinalityStats {
    let mut stats = FieldCardinalityStats::default();
    let mut counts = std::collections::BTreeMap::<String, u64>::new();

    for document in documents {
        match document.payload.get(field) {
            None => stats.missing_count += 1,
            Some(value) if value.is_null() => stats.null_count += 1,
            Some(value) => {
                stats.non_null_count += 1;
                let canonical = canonical_stat_value(value);
                *counts.entry(canonical).or_insert(0) += 1;
            }
        }
    }

    stats.distinct_count = counts.len() as u64;
    stats.sample_count = documents.len() as u64;
    let mut entries = counts.iter().collect::<Vec<_>>();
    entries.sort_by(|(left, _), (right, _)| compare_histogram_endpoints(left, right));
    stats.min_value = entries.first().map(|(value, _)| (*value).clone());
    stats.max_value = entries.last().map(|(value, _)| (*value).clone());
    stats.histogram_buckets = histogram_buckets(&entries);
    stats.heavy_hitters = heavy_hitters(&counts);
    stats.confidence = confidence_score(&stats);
    stats
}

fn histogram_buckets(entries: &[(&String, &u64)]) -> Vec<FieldHistogramBucket> {
    let bucket_count = entries.len().min(MAX_HISTOGRAM_BUCKETS);
    let mut buckets = Vec::with_capacity(bucket_count);

    for bucket_index in 0..bucket_count {
        let start = bucket_index * entries.len() / bucket_count;
        let end = ((bucket_index + 1) * entries.len() / bucket_count).max(start + 1);
        let slice = &entries[start..end.min(entries.len())];
        let Some((lower, _)) = slice.first() else {
            continue;
        };
        let Some((upper, _)) = slice.last() else {
            continue;
        };
        buckets.push(FieldHistogramBucket {
            lower: (*lower).clone(),
            upper: (*upper).clone(),
            count: slice.iter().map(|(_, count)| **count).sum(),
        });
    }

    buckets
}

fn heavy_hitters(counts: &std::collections::BTreeMap<String, u64>) -> Vec<FieldHeavyHitter> {
    let mut entries = counts
        .iter()
        .map(|(value, count)| FieldHeavyHitter {
            value: value.clone(),
            count: *count,
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.value.cmp(&right.value))
    });
    entries.truncate(MAX_HEAVY_HITTERS);
    entries
}

fn confidence_score(stats: &FieldCardinalityStats) -> u8 {
    if stats.sample_count == 0 {
        return 0;
    }
    let coverage = stats
        .non_null_count
        .saturating_add(stats.null_count)
        .saturating_mul(100)
        / stats.sample_count.max(1);
    coverage.min(100) as u8
}

fn canonical_stat_value(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

#[cfg(test)]
mod tests {
    use cassie_core::types::{DataType, FieldSchema, Schema};

    use crate::adapter::Midge;

    #[test]
    fn should_rebuild_cardinality_using_only_the_selected_collection_index_definitions() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        midge
            .create_database("peer", None)
            .expect("create peer database");
        let target = "postgres.public.target_stats";
        let peer = "peer.public.peer_stats";
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "value".to_owned(),
                data_type: DataType::Int,
                nullable: false,
            }],
        };
        for collection in [target, peer] {
            midge
                .create_collection(collection, schema.clone())
                .expect("create collection");
        }
        midge
            .put_document(
                target,
                Some("1".to_owned()),
                serde_json::json!({"value": 1}),
            )
            .expect("write member row");
        let make_index = |collection: &str, name: &str, version| crate::catalog::IndexMeta {
            definition_semantics_version: version,
            collection: collection.to_owned(),
            name: name.to_owned(),
            field: "value".to_owned(),
            fields: vec!["value".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: crate::catalog::IndexKind::Scalar,
            unique: false,
            options: std::collections::BTreeMap::new(),
        };
        midge
            .put_index(&make_index(target, "target_idx", 0))
            .expect("publish target index");
        let unsupported = make_index(peer, "peer_idx", u32::MAX);
        let mut peer_tx = midge.begin_data_rw_tx_for(peer).expect("open peer storage");
        peer_tx
            .put(
                Midge::index_key(peer, "peer_idx"),
                serde_json::to_vec(&unsupported).expect("encode unsupported definition"),
                None,
            )
            .expect("seed unsupported index definition");
        peer_tx
            .commit(midge.write_options_buffered())
            .expect("commit peer definition");

        // Act
        let target_stats = midge.rebuild_cardinality_stats_for_collection(target);
        let peer_stats = midge.rebuild_cardinality_stats_for_collection(peer);

        // Assert
        let target_stats = target_stats.expect("unrelated index is not read");
        let index = crate::catalog::CollectionCardinalityStats::index_key(
            &crate::catalog::IndexKind::Scalar,
            "target_idx",
        );
        assert_eq!(target_stats.index_cardinality(&index), Some(1));
        assert!(
            peer_stats.is_err(),
            "the selected index definition still validates"
        );
    }

    #[test]
    fn should_order_rebuilt_integer_histograms_by_exact_value() {
        type Fixture<'a> = (&'a str, DataType, &'a [i64], &'a [(&'a str, u64)]);

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let samples: [Fixture<'_>; 2] = [
            ("numbers", DataType::Int, &[2, 10], &[("2", 1), ("10", 1)]),
            (
                "wide_numbers",
                DataType::BigInt,
                &[
                    9_007_199_254_740_993,
                    -2,
                    10,
                    -10,
                    9_007_199_254_740_992,
                    10,
                ],
                &[
                    ("-10", 1),
                    ("-2", 1),
                    ("10", 2),
                    ("9007199254740992", 1),
                    ("9007199254740993", 1),
                ],
            ),
        ];
        for (collection, data_type, values, expected) in samples {
            midge
                .create_collection(
                    collection,
                    Schema {
                        fields: vec![FieldSchema {
                            name: "value".to_owned(),
                            data_type,
                            nullable: false,
                        }],
                    },
                )
                .expect("create typed collection");
            for (offset, value) in values.iter().enumerate() {
                midge
                    .put_document(
                        collection,
                        Some(offset.to_string()),
                        serde_json::json!({"value": value}),
                    )
                    .expect("write integer row");
            }

            // Act
            let stats = midge
                .rebuild_cardinality_stats_for_collection(collection)
                .expect("rebuild persisted field stats");

            // Assert
            let field = &stats.fields["value"];
            assert_eq!(
                field.min_value.as_deref(),
                expected.first().map(|item| item.0)
            );
            assert_eq!(
                field.max_value.as_deref(),
                expected.last().map(|item| item.0)
            );
            assert_eq!(field.distinct_count, u64::try_from(expected.len()).unwrap());
            assert_eq!(field.histogram_buckets.len(), expected.len());
            for (bucket, (value, count)) in field.histogram_buckets.iter().zip(expected) {
                assert_eq!(
                    (bucket.lower.as_str(), bucket.upper.as_str(), bucket.count),
                    (*value, *value, *count)
                );
            }
        }
    }
    #[test]
    fn should_admit_the_cardinality_rebuild_peak_before_publishing_statistics() {
        use crate::adapter::{request_test_support::TestRequest, CassieError};

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let collection = "bounded_distinct_values";
        midge
            .create_collection(
                collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: DataType::Text,
                        nullable: true,
                    }],
                },
            )
            .unwrap();
        for row in 0..8 {
            midge
                .put_document(
                    collection,
                    Some(row.to_string()),
                    serde_json::json!({"value": format!("{row}{}", "x".repeat(256))}),
                )
                .unwrap();
        }
        let sizing = TestRequest::default();
        let expected = midge
            .rebuild_cardinality_stats_with_controls(collection, &sizing.context())
            .unwrap();
        let peak = sizing.peak_query_memory_bytes();
        midge.delete_cardinality_stats(collection).unwrap();
        let refused = TestRequest::with_budget(peak - 1);
        let fitting = TestRequest::with_budget(peak);

        // Act
        let overage = midge.rebuild_cardinality_stats_with_controls(collection, &refused.context());
        let hint_after_refusal = midge.get_cardinality_stats(collection).unwrap();
        let rebuilt = midge
            .rebuild_cardinality_stats_with_controls(collection, &fitting.context())
            .unwrap();

        // Assert
        assert!(matches!(overage, Err(CassieError::ResourceLimit(_))));
        assert!(hint_after_refusal.is_none());
        assert_eq!(refused.current_query_memory_bytes(), 0);
        assert_eq!(fitting.current_query_memory_bytes(), 0);
        assert_eq!(rebuilt, expected);
        let field = rebuilt.field_stats("value").unwrap();
        assert_eq!(field.distinct_count, 8);
        assert_eq!(field.histogram_buckets.len(), 8);
        assert_eq!(field.heavy_hitters.len(), 8);
    }

}
