use super::{AdaptivePlanDiagnostics, Operator, OperatorFeedbackPlanDiagnostics};
use crate::logical::LogicalPlan;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReadAccessPath {
    #[default]
    Unknown,
    CollectionScan,
    PointLookup,
    IndexSeek,
    PrefixScan,
    RangeScan,
    SuffixRangeScan,
    OrderedBoundedScan,
    TableFunction,
    RuntimeJoin,
}

impl ReadAccessPath {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::CollectionScan => "collection_scan",
            Self::PointLookup => "point_lookup",
            Self::IndexSeek => "index_seek",
            Self::PrefixScan => "prefix_scan",
            Self::RangeScan => "range_scan",
            Self::SuffixRangeScan => "suffix_range_scan",
            Self::OrderedBoundedScan => "ordered_bounded_scan",
            Self::TableFunction => "table_function",
            Self::RuntimeJoin => "runtime_join",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PaginationStrategy {
    #[default]
    None,
    Limit,
    Offset,
    Keyset,
    DegradedOffset,
}

impl PaginationStrategy {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Limit => "limit",
            Self::Offset => "offset",
            Self::Keyset => "keyset",
            Self::DegradedOffset => "degraded_offset",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TopKMode {
    #[default]
    None,
    Heap,
    Storage,
}

impl TopKMode {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Heap => "heap",
            Self::Storage => "storage",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionShape {
    #[default]
    Unknown,
    RuntimeJoinDegraded,
    Collection,
    MaterializedProjection,
    Other,
}

impl ProjectionShape {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::RuntimeJoinDegraded => "runtime_join_degraded",
            Self::Collection => "collection",
            Self::MaterializedProjection => "materialized_projection",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EarlyStopMode {
    #[default]
    None,
    PointLookup,
    ScanLimit,
    Exists,
    StorageTopK,
    JoinedLimit,
    Keyset,
}

impl EarlyStopMode {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PointLookup => "point_lookup",
            Self::ScanLimit => "scan_limit",
            Self::Exists => "exists",
            Self::StorageTopK => "storage_top_k",
            Self::JoinedLimit => "joined_limit",
            Self::Keyset => "keyset",
        }
    }
}

/// Output columns derived for a plan, memoized while the plan is shared
/// behind an `Arc` and tagged with the catalog binding revision they were
/// derived under. Cloning yields an empty memo, so a cloned plan that is
/// then edited never reuses columns derived for the original.
#[derive(Default)]
pub struct PlanOutputMemo(OnceLock<(u64, Arc<dyn Any + Send + Sync>)>);

impl Clone for PlanOutputMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for PlanOutputMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PlanOutputMemo")
    }
}

impl PlanOutputMemo {
    pub fn get<T: Any + Send + Sync>(&self, revision: u64) -> Option<Arc<T>> {
        self.0
            .get()
            .filter(|(memo_revision, _)| *memo_revision == revision)
            .and_then(|(_, value)| Arc::clone(value).downcast().ok())
    }

    /// Records `value` unless the memo is already set.
    pub fn set<T: Any + Send + Sync>(&self, revision: u64, value: Arc<T>) {
        let _ = self.0.set((revision, value));
    }
}

/// Serde default for an absent collection schema, without requiring `Schema: Default`.
fn no_collection_schema<Schema>() -> Option<Schema> {
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(
    serialize = "Schema: Serialize",
    deserialize = "Schema: Deserialize<'de>"
))]
pub struct PhysicalPlan<A = (), Schema = ()> {
    pub collection: String,
    pub operators: Vec<Operator>,
    pub logical: LogicalPlan<A>,
    #[serde(default = "no_collection_schema")]
    pub collection_schema: Option<Schema>,
    pub estimates: PlanEstimates,
    /// The statistics behind the estimates and choices; none for a command.
    pub statistics: Vec<super::PlannedStatistics>,
    #[serde(default)]
    pub operator_feedback: OperatorFeedbackPlanDiagnostics,
    #[serde(default)]
    pub adaptive_plan: AdaptivePlanDiagnostics,
    pub read: PhysicalReadPlan,
    pub top_k: PhysicalTopKPlan,
    pub join: PhysicalJoinPlan,
    pub aggregate: PhysicalAggregatePlan,
    pub projection: PhysicalProjectionPlan,
    #[serde(skip)]
    pub output_memo: PlanOutputMemo,
    /// The pgwire row description, kept apart from the executor's result shape.
    #[serde(skip)]
    pub wire_output_memo: PlanOutputMemo,
    /// Whether results of this plan may be replayed, under one catalog binding.
    #[serde(skip)]
    pub result_cache_memo: PlanOutputMemo,
    /// Optional immutable execution bindings for this exact shared plan.
    #[serde(skip)]
    pub execution_memo: PlanOutputMemo,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalReadPlan {
    pub predicate_pushdown: bool,
    pub projected_scan_fields: Vec<String>,
    pub scan_limit: Option<usize>,
    pub selected_index: Option<String>,
    pub covered_index: bool,
    pub column_batch_index: Option<String>,
    #[serde(default)]
    pub access_path: ReadAccessPath,
    #[serde(default)]
    pub access_path_reason: String,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub pagination_strategy: PaginationStrategy,
    #[serde(default)]
    pub early_stop: EarlyStopMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalTopKPlan {
    pub enabled: bool,
    pub limit: Option<usize>,
    #[serde(default)]
    pub mode: TopKMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalJoinPlan {
    pub strategy: Option<String>,
    #[serde(default)]
    pub enumeration: String,
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub legality_barriers: Vec<String>,
    #[serde(default)]
    pub properties: PhysicalJoinProperties,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub sort_required: bool,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub vectorized: PhysicalVectorizedJoinPlan,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalJoinProperties {
    #[serde(default)]
    pub required_columns: Vec<String>,
    #[serde(default)]
    pub required_ordering: Vec<String>,
    #[serde(default)]
    pub parameterized: bool,
    #[serde(default)]
    pub rewindable: bool,
    #[serde(default)]
    pub bounded: bool,
    #[serde(default)]
    pub memory_bound: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalVectorizedJoinPlan {
    #[serde(default)]
    pub candidate: bool,
    #[serde(default)]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalAggregatePlan {
    pub parallel_candidate: bool,
    pub acceleration: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PhysicalProjectionPlan {
    #[serde(default)]
    pub shape: ProjectionShape,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlanEstimates {
    pub cost_model_version: u32,
    pub scan_rows: u64,
    pub index_rows: u64,
    pub join_rows: u64,
    pub search_rows: u64,
    pub vector_rows: u64,
    pub aggregate_rows: u64,
    pub scan_cost: u64,
    pub index_cost: u64,
    pub selected_cost: u64,
    pub cost_source: String,
    pub rejected_alternatives: Vec<String>,
}
