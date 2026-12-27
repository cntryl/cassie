pub mod clone_footprint;
pub mod collections;
pub mod column_storage;
pub mod copy_decode;
pub mod graph;
pub mod graph_key_index;
pub use column_storage::{ColumnCompression, ColumnStorage, ColumnStorageSetting};
pub mod composite_alter;
pub mod composite_reconcile;
pub mod composite_types;
pub mod composite_unique;
pub mod consistency;
pub mod constraints;
pub mod controlled_name;
pub mod domain_types;
pub mod enum_alter;
pub mod enum_reconcile;
pub mod enum_types;
pub use controlled_name::trim_checked as trim_catalog_name_controlled;
pub mod function_resolution;
pub mod graph_resolution;
pub mod graph_schema;
pub mod indexes;
pub mod maintenance;
pub mod metadata;
pub mod object_comment;
pub mod operational;
pub mod programs;
pub mod property_graph_definition;
pub mod property_graphs;
pub mod relation_row_type;
pub mod repair;
pub mod retention;
pub mod roles;
pub mod rollups;
pub use cassie_core::catalog::scope;
pub mod sequence_state;
pub mod sequences;
pub mod table_definition;
pub mod user_type_resolution;

pub use collections::is_sql_materialized_view;
pub use collections::{
    materialized_output_collection, CollectionMeta, CollectionStorageMode,
    MaterializedProjectionMeta, MaterializedProjectionSpec, MaterializedProjectionState,
    NamespaceMeta, ProjectionComparisonReportMeta, ProjectionFreshness,
    ProjectionHashAlgorithmMeta, ProjectionHashCoverageMeta, ProjectionHashMeta,
    ProjectionIntegrityReportMeta, ProjectionKind, ProjectionMeta, ProjectionRebuildState,
    ProjectionRebuildVerificationMeta, ProjectionSwapMeta, ProjectionVerificationState,
    ProjectionVersionMeta, ProjectionVersionState,
};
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
pub use metadata::ControlledCatalogSnapshot;
#[doc(hidden)]
pub use metadata::FunctionInputScope;
pub use object_comment::{ObjectCommentAddress, ObjectCommentMeta};
pub use operational::{OperationalAssignmentMeta, OperationalAssignmentState};
pub use property_graphs::{
    GraphEdgeMeta, GraphEndpointMeta, GraphKeyColumn, GraphLabelMeta, GraphPropertyMeta,
    GraphVertexMeta, PropertyGraphMeta,
};
pub const SQL_MATERIALIZED_VIEW_OPTION: &str = "cassie.sql_materialized_view";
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
    derive_scoped_name, is_reserved_namespace, is_system_schema, local_name, name_matches,
    parse_name, qualifier_variants, relation_belongs_to_database, relation_database_name,
    relation_schema_name, schema_belongs_to_database, schema_database_name, split_identifier_path,
    DatabaseMeta, ParsedName, RelationId, SchemaId, DEFAULT_SCHEMA, INFORMATION_SCHEMA,
    PG_CATALOG_SCHEMA,
};
pub use sequences::{
    SequenceCursor, SequenceError, SequenceMeta, SequenceOptions, SequenceOwner,
    SequenceParameters, SequencePersistence,
};
