use super::{
    scalar_index_plan_shape, time_series, BTreeSet, CollectionCardinalityStats, IndexKind,
    IndexMeta, LogicalPlan, PlanEstimates, ScalarIndexPlanPath, ScalarIndexPlanShape,
};
use cassie_core::catalog::scope::name_matches;
use std::hash::BuildHasher;

#[derive(Debug, Clone)]
pub struct ReadOperatorCandidate {
    pub label: String,
    pub selected_index: Option<String>,
    pub operator_family: &'static str,
    pub estimated_rows: u64,
    pub base_cost: u64,
    pub base_selected: bool,
    pub index: Option<IndexMeta>,
}

#[derive(Debug, Clone)]
pub struct ReadOperatorSelection {
    pub base_selected_index: Option<String>,
    pub candidates: Vec<ReadOperatorCandidate>,
}

pub fn read_operator_selection<S: BuildHasher, A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> ReadOperatorSelection {
    let base_selected_index =
        base_selected_index(plan, indexes, not_null_fields, cardinality_stats);
    let scan_estimates = PlanEstimates::from_plan(plan, None, cardinality_stats);
    let mut candidates = vec![ReadOperatorCandidate {
        label: "row_scan".to_string(),
        selected_index: None,
        operator_family: "row_scan",
        estimated_rows: scan_estimates.scan_rows,
        base_cost: scan_estimates.scan_cost,
        base_selected: base_selected_index.is_none(),
        index: None,
    }];

    for index in scalar_candidates(plan, indexes, not_null_fields, cardinality_stats) {
        let estimates =
            PlanEstimates::from_plan(plan, Some(index.name.as_str()), cardinality_stats);
        candidates.push(ReadOperatorCandidate {
            label: format!("index:{}", index.name),
            selected_index: Some(index.name.clone()),
            operator_family: "index_read",
            estimated_rows: estimates.index_rows,
            base_cost: estimates.index_cost,
            base_selected: base_selected_index.as_deref() == Some(index.name.as_str()),
            index: Some(index),
        });
    }

    if let Some(selected_index) = base_selected_index.as_deref() {
        if candidates
            .iter()
            .all(|candidate| candidate.selected_index.as_deref() != Some(selected_index))
        {
            if let Some(index) = indexes.iter().find(|index| index.name == selected_index) {
                let estimates =
                    PlanEstimates::from_plan(plan, Some(index.name.as_str()), cardinality_stats);
                candidates.push(ReadOperatorCandidate {
                    label: format!("index:{}", index.name),
                    selected_index: Some(index.name.clone()),
                    operator_family: "index_read",
                    estimated_rows: estimates.index_rows,
                    base_cost: estimates.index_cost,
                    base_selected: true,
                    index: Some(index.clone()),
                });
            }
        }
    }

    ReadOperatorSelection {
        base_selected_index,
        candidates,
    }
}

pub fn base_selected_index<S: BuildHasher, A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> Option<String> {
    let collection = super::source_identity::physical_collection(&plan.source)?;
    let equality_fields = plan
        .filter
        .as_ref()
        .map_or_default(super::equality_filter_fields);
    let equality_expressions = plan
        .filter
        .as_ref()
        .map_or_default(super::equality_filter_expressions);
    let scalar = scalar_candidates(plan, indexes, not_null_fields, cardinality_stats)
        .into_iter()
        .find(|index| {
            scalar_index_matches_plan(
                plan,
                index,
                not_null_fields,
                &equality_fields,
                &equality_expressions,
            )
        })
        .map(|index| index.name.clone());
    scalar.or_else(|| {
        plan.filter
            .as_ref()
            .and_then(|filter| time_series::selected_time_series_index(collection, filter, indexes))
    })
}

fn scalar_candidates<S: BuildHasher, A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    indexes: &[IndexMeta],
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> Vec<IndexMeta> {
    let Some(collection) = super::source_identity::physical_collection(&plan.source) else {
        return Vec::new();
    };
    let equality_fields = plan
        .filter
        .as_ref()
        .map_or_default(super::equality_filter_fields);
    let equality_expressions = plan
        .filter
        .as_ref()
        .map_or_default(super::equality_filter_expressions);
    let mut scalar = indexes
        .iter()
        .filter(|index| collection == index.collection && index.kind == IndexKind::Scalar)
        .filter(|index| {
            super::partial_index::matches(plan.filter.as_ref(), index.predicate_in_sql().as_deref())
        })
        .filter(|index| {
            scalar_index_matches_plan(
                plan,
                index,
                not_null_fields,
                &equality_fields,
                &equality_expressions,
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    scalar.sort_by(|left, right| {
        compare_scalar_index_candidates(
            plan,
            collection,
            left,
            right,
            not_null_fields,
            cardinality_stats,
        )
    });
    scalar
}

fn scalar_index_matches_plan<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
    not_null_fields: &BTreeSet<String>,
    equality_fields: &BTreeSet<String>,
    equality_expressions: &BTreeSet<String>,
) -> bool {
    if index.expressions.is_empty() {
        let field_match = index.normalized_fields().iter().all(|field| {
            equality_fields.contains(
                &cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field),
            )
        });
        return scalar_index_plan_shape(plan, index, not_null_fields).is_some()
            || field_match
            || super::scalar_paths::scalar_index_order_proof_missing_candidate(
                plan,
                index,
                not_null_fields,
            );
    }

    let field_match = index.normalized_fields().iter().all(|field| {
        equality_fields
            .contains(&cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field))
    });
    let expression_match = index
        .expressions_in_sql()
        .iter()
        .all(|expression| equality_expressions.contains(expression));
    scalar_index_plan_shape(plan, index, not_null_fields).is_some()
        || (field_match && expression_match)
}

fn compare_scalar_index_candidates<S: BuildHasher, A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    collection: &str,
    left: &IndexMeta,
    right: &IndexMeta,
    not_null_fields: &BTreeSet<String>,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> std::cmp::Ordering {
    match (
        scalar_index_plan_shape(plan, left, not_null_fields),
        scalar_index_plan_shape(plan, right, not_null_fields),
    ) {
        (Some(left_shape), Some(right_shape)) => scalar_index_shape_rank(&left_shape)
            .cmp(&scalar_index_shape_rank(&right_shape))
            .then_with(|| {
                right_shape
                    .equality_prefix_len
                    .cmp(&left_shape.equality_prefix_len)
            })
            .then_with(|| {
                right_shape
                    .order_columns_used
                    .cmp(&left_shape.order_columns_used)
            })
            .then_with(|| {
                index_estimate(collection, left, cardinality_stats).cmp(&index_estimate(
                    collection,
                    right,
                    cardinality_stats,
                ))
            })
            .then_with(|| {
                let right_specificity =
                    right.normalized_fields().len() + right.normalized_expressions().len();
                let left_specificity =
                    left.normalized_fields().len() + left.normalized_expressions().len();
                right_specificity.cmp(&left_specificity)
            })
            .then_with(|| left.name.cmp(&right.name)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => index_estimate(collection, left, cardinality_stats)
            .cmp(&index_estimate(collection, right, cardinality_stats))
            .then_with(|| {
                let right_specificity =
                    right.normalized_fields().len() + right.normalized_expressions().len();
                let left_specificity =
                    left.normalized_fields().len() + left.normalized_expressions().len();
                right_specificity.cmp(&left_specificity)
            })
            .then_with(|| left.name.cmp(&right.name)),
    }
}

/// Reading a filter's candidates and sorting them loses to an index that also
/// provides the order for the same equality keys, and beats an ordered scan
/// that has no equality key to seek by.
fn scalar_index_shape_rank(shape: &ScalarIndexPlanShape) -> u8 {
    let sorts_candidates = !shape.order_satisfied && shape.order_columns_used == 0;
    match shape.path {
        ScalarIndexPlanPath::OrderedBoundedScan if shape.equality_prefix_len > 0 => 3,
        ScalarIndexPlanPath::OrderedBoundedScan => 5,
        ScalarIndexPlanPath::SuffixRangeScan => 6,
        _ if sorts_candidates => 4,
        ScalarIndexPlanPath::IndexSeek => 0,
        ScalarIndexPlanPath::PrefixScan => 1,
        ScalarIndexPlanPath::RangeScan => 2,
    }
}

fn index_estimate<S: BuildHasher>(
    collection: &str,
    index: &IndexMeta,
    cardinality_stats: &std::collections::HashMap<String, CollectionCardinalityStats, S>,
) -> u64 {
    cardinality_stats
        .get(collection)
        .or_else(|| {
            cardinality_stats
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, stats)| stats)
        })
        .filter(|stats| stats.hydrated)
        .and_then(|stats| {
            stats.index_cardinality(&CollectionCardinalityStats::index_key(
                &index.kind,
                &index.name,
            ))
        })
        .unwrap_or(u64::MAX)
}
