//! Stored-object metadata maps owned alongside relations and namespaces.

use cassie_core::catalog::composite_type::CompositeTypeMeta;
use cassie_core::catalog::domain_type::DomainTypeMeta;
use cassie_core::catalog::enum_type::EnumTypeMeta;
use cassie_core::catalog::object_comment::ObjectCommentMeta;
use cassie_core::catalog::operational::OperationalAssignmentMeta;
use cassie_core::catalog::projection::ProjectionComparisonReportMeta;
use cassie_core::catalog::projection_reports::{
    ProjectionConsistencyReportMeta, ProjectionRepairReportMeta,
};
use cassie_core::catalog::property_graph::PropertyGraphMeta;
use cassie_core::catalog::retention::RetentionPolicyMeta;
use cassie_core::catalog::role::{RoleMeta, RoleObjectGrantMeta};
use cassie_core::catalog::sequence::SequenceMeta;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_sql::catalog_declarations::IndexMeta;
use cassie_sql::declarations::FieldConstraint;
use cassie_sql::maintenance_declarations::MaintenanceDebtMeta;
use cassie_sql::rollup_declarations::RollupMeta;
use cassie_sql::routine_declarations::{ExtensionMeta, FunctionMeta, ProcedureMeta, ViewMeta};
use cassie_vector::types::VectorIndexRecord;

use std::fmt;

use super::CatalogMap;

macro_rules! object_maps {
    ($($field:ident: $value:ty),* $(,)?) => {
        /// Stored-object maps, in the order snapshots lock, clone and charge them.
        ///
        /// `A` is the SQL syntax attachment carried by stored constraints.
        /// Fields are public so the engine's transaction coordinator can name
        /// each map when it scopes, forks and publishes a snapshot.
        #[doc(hidden)]
        pub struct CatalogObjectMaps<A = ()> {
            $(
                #[doc = concat!("Stored `", stringify!($field), "` records.")]
                pub $field: CatalogMap<$value>,
            )*
        }

        impl<A> Clone for CatalogObjectMaps<A> {
            fn clone(&self) -> Self {
                Self {
                    $($field: self.$field.clone()),*
                }
            }
        }

        impl<A> Default for CatalogObjectMaps<A> {
            fn default() -> Self {
                Self {
                    $($field: CatalogMap::new()),*
                }
            }
        }

        impl<A: fmt::Debug> fmt::Debug for CatalogObjectMaps<A> {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter
                    .debug_struct("CatalogObjectMaps")
                    $(.field(stringify!($field), &self.$field))*
                    .finish()
            }
        }

        impl<A> CatalogObjectMaps<A> {
            /// Whether every map shares its backing allocation with `other`'s.
            #[must_use]
            pub fn ptr_eq(&self, other: &Self) -> bool {
                true $(&& self.$field.ptr_eq(&other.$field))*
            }
        }

        impl<A: Clone> CatalogObjectMaps<A> {
            /// Copies every map into an independent backing allocation.
            #[must_use]
            pub fn detached_clone(&self) -> Self {
                Self {
                    $($field: self.$field.detached_clone()),*
                }
            }
        }
    };
}

object_maps! {
    constraints: Vec<FieldConstraint<A>>,
    indexes: IndexMeta,
    property_graphs: PropertyGraphMeta,
    functions: FunctionMeta,
    procedures: ProcedureMeta,
    extensions: ExtensionMeta,
    composite_types: CompositeTypeMeta,
    domain_types: DomainTypeMeta,
    enum_types: EnumTypeMeta,
    views: ViewMeta,
    roles: RoleMeta,
    sequences: SequenceMeta,
    rollups: RollupMeta,
    retention_policies: RetentionPolicyMeta,
    vector_indexes: VectorIndexRecord,
    cardinality: CollectionCardinalityStats,
    projection_comparison_reports: ProjectionComparisonReportMeta,
    projection_consistency_reports: ProjectionConsistencyReportMeta,
    projection_repair_reports: ProjectionRepairReportMeta,
    operational_assignments: OperationalAssignmentMeta,
    maintenance_debts: MaintenanceDebtMeta,
    object_comments: ObjectCommentMeta,
    role_object_grants: RoleObjectGrantMeta,
}
