//! L1 physical-plan cache identity, recency and bounded eviction.
use crate::planner::logical::LogicalPlan;
use crate::planner::physical::PhysicalPlan;
use crate::runtime::RuntimeState;
use crate::sql::ast::QuerySource;
use cassie_planner::physical::Operator;
use cassie_runtime::cache::{ExecutionMode, ParameterShape, PlanCacheKey};
use std::sync::Arc;

fn sample_plan(collection: &str) -> PhysicalPlan {
    PhysicalPlan {
        collection: collection.to_string(),
        operators: vec![Operator::Scan, Operator::Filter, Operator::Project],
        estimates: cassie_planner::physical::PlanEstimates::default(),
        statistics: Vec::new(),
        operator_feedback: cassie_planner::physical::OperatorFeedbackPlanDiagnostics::default(),
        adaptive_plan: cassie_planner::physical::AdaptivePlanDiagnostics::default(),
        read: cassie_planner::physical::PhysicalReadPlan {
            access_path: cassie_planner::physical::ReadAccessPath::CollectionScan,
            access_path_reason: "sample-plan".to_string(),
            ..cassie_planner::physical::PhysicalReadPlan::default()
        },
        top_k: cassie_planner::physical::PhysicalTopKPlan::default(),
        join: cassie_planner::physical::PhysicalJoinPlan::default(),
        aggregate: cassie_planner::physical::PhysicalAggregatePlan::default(),
        projection: cassie_planner::physical::PhysicalProjectionPlan {
            shape: cassie_planner::physical::ProjectionShape::Collection,
        },
        output_memo: cassie_planner::physical::PlanOutputMemo::default(),
        wire_output_memo: cassie_planner::physical::PlanOutputMemo::default(),
        result_cache_memo: cassie_planner::physical::PlanOutputMemo::default(),
        execution_memo: cassie_planner::physical::PlanOutputMemo::default(),
        collection_schema: None,
        logical: LogicalPlan {
            command: None,
            source: QuerySource::Collection(
                crate::sql::IdentifierPath::parse("bench_documents")
                    .expect("benchmark relation path"),
            ),
            collection: "bench_documents".to_string(),
            ctes: Vec::new(),
            distinct: false,
            distinct_on: Vec::new(),
            projection: Vec::new(),
            filter: None,
            group_by: Vec::new(),
            grouping_subtotal: false,
            having: None,
            order: Vec::new(),
            limit: Some(crate::sql::ast::Expr::IntegerLiteral(20)),
            offset: None,
            set: None,
        },
    }
}

#[test]
fn should_reuse_cached_plan_arc_on_lookup() {
    // Arrange
    let runtime = RuntimeState::new(crate::config::CassieRuntimeLimits::default()).unwrap();
    let key = PlanCacheKey {
        sql_fingerprint: 42,
        schema_epoch: 1,
        index_feedback_epoch: 3,
        cost_model_version: 1,
        adaptive_config_hash: 0,
        parameter_shape: vec![ParameterShape::Int64],
        mode: ExecutionMode::SimpleQuery,
        database: Some("postgres".to_string()),
        search_path: vec!["public".to_string()],
        dml: None,
    };
    runtime.plan_cache_store(key.clone(), Arc::new(sample_plan("bench_documents")), false);

    // Act
    let first = runtime
        .plan_cache_lookup(&key, |_| true)
        .expect("cached plan");
    let second = runtime
        .plan_cache_lookup(&key, |_| true)
        .expect("cached plan");

    // Assert
    assert!(Arc::ptr_eq(&first.plan, &second.plan));
}

fn plan_key(fingerprint: u64) -> PlanCacheKey {
    PlanCacheKey {
        sql_fingerprint: fingerprint,
        schema_epoch: 1,
        index_feedback_epoch: 0,
        cost_model_version: 1,
        adaptive_config_hash: 0,
        parameter_shape: Vec::new(),
        mode: ExecutionMode::SimpleQuery,
        database: Some("postgres".to_string()),
        search_path: vec!["public".to_string()],
        dml: None,
    }
}

fn runtime_with_capacity(entries: usize) -> RuntimeState {
    RuntimeState::new(crate::config::CassieRuntimeLimits {
        plan_cache_entries: entries,
        ..crate::config::CassieRuntimeLimits::default()
    })
    .unwrap()
}

fn store(runtime: &RuntimeState, fingerprint: u64) -> Arc<PhysicalPlan> {
    let plan = Arc::new(sample_plan(&format!("plan_{fingerprint}")));
    runtime.plan_cache_store(plan_key(fingerprint), Arc::clone(&plan), false);
    plan
}

fn resident(runtime: &RuntimeState, fingerprints: &[u64]) -> Vec<bool> {
    fingerprints
        .iter()
        .map(|fingerprint| {
            runtime
                .plan_cache_lookup(&plan_key(*fingerprint), |_| true)
                .is_some()
        })
        .collect()
}

#[test]
fn should_evict_the_least_recently_inserted_plan_at_capacity() {
    // Arrange
    let runtime = runtime_with_capacity(2);
    store(&runtime, 1);
    store(&runtime, 2);

    // Act
    store(&runtime, 3);

    // Assert
    assert_eq!(runtime.plan_cache_entry_count(), 2);
    assert_eq!(runtime.snapshot().plan_cache.evictions, 1);
    assert_eq!(resident(&runtime, &[1, 2, 3]), vec![false, true, true]);
}

#[test]
fn should_protect_a_plan_hit_from_the_next_eviction() {
    // Arrange
    let runtime = runtime_with_capacity(3);
    store(&runtime, 1);
    store(&runtime, 2);
    store(&runtime, 3);
    runtime
        .plan_cache_lookup(&plan_key(1), |_| true)
        .expect("hit the oldest plan");

    // Act
    store(&runtime, 4);

    // Assert
    assert_eq!(runtime.snapshot().plan_cache.evictions, 1);
    assert_eq!(resident(&runtime, &[2]), vec![false]);
    assert_eq!(resident(&runtime, &[1, 3, 4]), vec![true, true, true]);
}

#[test]
fn should_serve_the_replacement_plan_for_a_resident_key() {
    // Arrange
    let runtime = runtime_with_capacity(2);
    store(&runtime, 1);

    // Act
    let replacement = store(&runtime, 1);

    // Assert
    assert_eq!(runtime.plan_cache_entry_count(), 1);
    let hit = runtime
        .plan_cache_lookup(&plan_key(1), |_| true)
        .expect("replaced plan");
    assert!(Arc::ptr_eq(&hit.plan, &replacement));
}

#[test]
fn should_refresh_recency_when_replacing_a_resident_key() {
    // Arrange
    let runtime = runtime_with_capacity(2);
    store(&runtime, 1);
    store(&runtime, 2);

    // Act
    store(&runtime, 1);
    store(&runtime, 3);

    // Assert
    assert_eq!(runtime.snapshot().plan_cache.evictions, 1);
    assert_eq!(resident(&runtime, &[2]), vec![false]);
    assert_eq!(resident(&runtime, &[1, 3]), vec![true, true]);
}

#[test]
fn should_evict_in_recency_order_after_repeated_hits() {
    // Arrange
    let runtime = runtime_with_capacity(3);
    store(&runtime, 1);
    store(&runtime, 2);
    store(&runtime, 3);
    for fingerprint in [3, 1, 2, 1] {
        runtime
            .plan_cache_lookup(&plan_key(fingerprint), |_| true)
            .expect("hit");
    }

    // Act
    store(&runtime, 4);
    store(&runtime, 5);

    // Assert
    assert_eq!(runtime.snapshot().plan_cache.evictions, 2);
    assert_eq!(resident(&runtime, &[3, 2]), vec![false, false]);
    assert_eq!(resident(&runtime, &[1, 4, 5]), vec![true, true, true]);
}

#[test]
fn should_start_recency_fresh_after_invalidation() {
    // Arrange
    let runtime = runtime_with_capacity(2);
    store(&runtime, 1);
    store(&runtime, 2);
    runtime.invalidate_plan_cache();

    // Act
    store(&runtime, 3);
    store(&runtime, 4);
    store(&runtime, 5);

    // Assert
    assert_eq!(runtime.plan_cache_entry_count(), 2);
    assert_eq!(runtime.snapshot().plan_cache.evictions, 1);
    assert_eq!(resident(&runtime, &[1, 2, 3]), vec![false, false, false]);
    assert_eq!(resident(&runtime, &[4, 5]), vec![true, true]);
}
