pub mod cardinality;
pub use cassie_catalog::catalog::collections;
pub mod column_defaults;
mod generated_names;
pub use cassie_catalog::catalog::column_storage;
#[cfg(test)]
#[path = "function_input_tests.rs"]
mod function_input_tests;
mod query_indexes;
pub use cassie_catalog::catalog::composite_alter;
pub use cassie_catalog::catalog::composite_reconcile;
pub use cassie_catalog::catalog::composite_types;
pub use cassie_catalog::catalog::composite_unique;
pub use cassie_catalog::catalog::consistency;
pub use cassie_catalog::catalog::constraints;
use cassie_catalog::catalog::controlled_name;
pub use cassie_catalog::catalog::domain_types;
pub use cassie_catalog::catalog::enum_alter;
pub use cassie_catalog::catalog::enum_reconcile;
pub use cassie_catalog::catalog::enum_types;
pub use cassie_catalog::catalog::function_resolution;
pub use cassie_catalog::catalog::graph_key_index;
pub use cassie_catalog::catalog::graph_resolution;
pub use cassie_catalog::catalog::graph_schema;
pub use cassie_catalog::catalog::indexes;
pub use cassie_catalog::catalog::maintenance;
pub use cassie_catalog::catalog::metadata;
pub(crate) use controlled_name::trim_checked as trim_catalog_name_controlled;
pub(crate) use generated_names::{free_sequence_name, generated_object_name};
pub(crate) use query_indexes::CatalogQueryIndexes;
pub mod rest_catalog;
pub use cassie_catalog::catalog::object_comment;
pub use cassie_catalog::catalog::operational;
pub use cassie_catalog::catalog::programs;
pub use cassie_catalog::catalog::property_graph_definition;
pub use cassie_catalog::catalog::property_graphs;
pub use cassie_catalog::catalog::relation_row_type;
pub use cassie_catalog::catalog::repair;
pub use cassie_catalog::catalog::retention;
pub use cassie_catalog::catalog::roles;
pub use cassie_catalog::catalog::rollups;
pub use cassie_catalog::object_identity;
pub(crate) mod schemas;
pub use cassie_catalog::catalog::sequence_state;
pub use cassie_catalog::catalog::sequences;
pub use cassie_catalog::catalog::user_type_resolution;
pub use cassie_core::catalog::scope;
pub(crate) mod virtual_tableoid;
pub mod virtual_views;

pub use cardinality::{
    index_cardinality_key, payload_contains_index_membership, payload_contains_vector_membership,
    vector_index_cardinality_key, CollectionCardinalityStats, FieldCardinalityStats,
    FieldHeavyHitter, FieldHistogramBucket, IndexCardinalityStats,
};
pub(crate) use collections::is_sql_materialized_view;
pub use collections::{
    materialized_output_collection, CollectionMeta, CollectionStorageMode,
    MaterializedProjectionMeta, MaterializedProjectionSpec, MaterializedProjectionState,
    NamespaceMeta, ProjectionComparisonReportMeta, ProjectionFreshness,
    ProjectionHashAlgorithmMeta, ProjectionHashCoverageMeta, ProjectionHashMeta,
    ProjectionIntegrityReportMeta, ProjectionKind, ProjectionMeta, ProjectionRebuildState,
    ProjectionRebuildVerificationMeta, ProjectionSwapMeta, ProjectionVerificationState,
    ProjectionVersionMeta, ProjectionVersionState,
};
pub use column_defaults::{
    coerce_default_literal, evaluate_volatile_default, parse_volatile_default_expression,
    volatile_default_accepts, volatile_default_varies_by_row,
};
pub use column_storage::{ColumnCompression, ColumnStorage, ColumnStorageSetting};
pub use composite_types::{CompositeTypeMeta, COMPOSITE_TYPE_FORMAT_VERSION};
pub use composite_unique::{
    composite_primary_key_constraints, composite_primary_key_indexes, composite_unique_constraints,
    composite_unique_indexes, conflicting_unique_membership, enforces_single_column_uniqueness,
    is_composite_primary_key_member, is_composite_unique_member, single_column_keys,
    unique_constraint_indexes, CompositeUnique,
};
pub use consistency::{
    ProjectionConsistencyReportMeta, ProjectionManifestHashMetadata,
    ProjectionManifestRangeSummary, ProjectionManifestRootSummary,
    ProjectionManifestRowHashSummary, ProjectionVerificationManifest,
};
pub use constraints::{
    generated_constraint_name, merge_constraint_set, name_new_constraints, ConstraintCheck,
    ConstraintOperator, DefaultSequenceOwnership, FieldConstraint, IdentityGeneration,
    NotNullOwnership, UniqueNullPolicy,
};
pub use domain_types::{same_stored_relation, DomainTypeMeta, DOMAIN_TYPE_FORMAT_VERSION};
pub use enum_types::{EnumTypeMeta, ENUM_TYPE_FORMAT_VERSION};
pub use indexes::{
    ColumnBatchChunkMeta, ColumnBatchFieldSummary, ColumnBatchMetadata, ColumnBatchNumericSum,
    ColumnBatchRow, ColumnBatchSegmentMeta, IndexKind, IndexMeta,
};
pub use maintenance::MaintenanceDebtMeta;
pub use metadata::Catalog;
pub(crate) use metadata::ControlledCatalogSnapshot;
#[doc(hidden)]
pub use metadata::FunctionInputScope;
pub use object_comment::{ObjectCommentAddress, ObjectCommentMeta};
pub use operational::{OperationalAssignmentMeta, OperationalAssignmentState};
pub use property_graphs::{
    GraphEdgeMeta, GraphEndpointMeta, GraphKeyColumn, GraphLabelMeta, GraphPropertyMeta,
    GraphVertexMeta, PropertyGraphMeta,
};
pub(crate) const SQL_MATERIALIZED_VIEW_OPTION: &str = "cassie.sql_materialized_view";
pub use cassie_sql::sequence_default::{
    canonical_nextval_expression, parse_nextval_default_expression, serial_sequence_name,
};
pub use programs::{
    ExtensionMeta, FunctionArgMeta, FunctionMeta, ProcedureMeta, VectorAnnCatalogIdentityIds,
    VectorCatalogIdentitySet, VectorDistanceOperatorIds, ViewMeta, Volatility,
};
pub use repair::ProjectionRepairReportMeta;
pub use retention::{
    RetentionEnforcementMode, RetentionPolicyMeta, RetentionPolicyState, RetentionScheduleState,
};
pub use roles::{
    normalize_role_name, RoleGrantTarget, RoleMeta, RoleObjectGrantMeta, RoleObjectPrivilege,
    PUBLIC_ROLE_ID,
};
pub use rollups::{
    output_collection_name, RollupAggregateMeta, RollupDefinition, RollupMeta, RollupRefreshCursor,
    RollupState,
};

pub use scope::{
    canonical_identifier_component, canonical_relation_name, canonical_schema_name,
    derive_scoped_name, is_reserved_namespace, is_system_schema, is_temporary_schema, local_name,
    name_matches, parse_name, qualifier_variants, relation_belongs_to_database,
    relation_database_name, relation_schema_name, schema_belongs_to_database, schema_database_name,
    split_identifier_path, DatabaseMeta, ParsedName, RelationId, SchemaId, DEFAULT_SCHEMA,
    INFORMATION_SCHEMA, PG_CATALOG_SCHEMA,
};
pub use sequences::{
    SequenceCursor, SequenceError, SequenceMeta, SequenceOptions, SequenceOwner,
    SequenceParameters, SequencePersistence,
};
