//! Read guards over every catalog map, with the ordered clone, charge and comparison logic.

use std::sync::Arc;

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
use cassie_core::catalog::scope::DatabaseMeta;
use cassie_core::catalog::sequence::SequenceMeta;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_core::catalog::storage_metadata::{CollectionMeta, NamespaceMeta};
use cassie_core::request::accounted::retained::add;
use cassie_sql::catalog_declarations::{IndexMeta, ProjectionMeta};
use cassie_sql::declarations::FieldConstraint;
use cassie_sql::maintenance_declarations::MaintenanceDebtMeta;
use cassie_sql::rollup_declarations::RollupMeta;
use cassie_sql::routine_declarations::{ExtensionMeta, FunctionMeta, ProcedureMeta, ViewMeta};
use cassie_vector::types::VectorIndexRecord;

use super::delta::is_transaction_map;
use super::{arc_bytes, catalog_map_arc_bytes, CaptureBoundary};
use crate::snapshot::{
    clone_delta_map, clone_map, delta_map_bytes, sequence_definitions_exact_eq, ExactMetadataEq,
    HeapBytes, SnapshotControls,
};
use crate::state::{CatalogMap, CatalogMapReadGuard, CatalogObjectMaps, CatalogState};
use crate::{CatalogRevisions, CollectionSchema};

macro_rules! catalog_maps {
    ($($field:ident: $value:ty),* $(,)?) => {
        /// Read guards over every catalog map, acquired together in capture order.
        pub(super) struct CatalogReadGuards<'a, A> {
            pub(super) databases: CatalogMapReadGuard<'a, DatabaseMeta>,
            pub(super) collections: CatalogMapReadGuard<'a, CollectionMeta>,
            pub(super) namespaces: CatalogMapReadGuard<'a, NamespaceMeta>,
            pub(super) schemas: CatalogMapReadGuard<'a, CollectionSchema>,
            pub(super) projections: CatalogMapReadGuard<'a, ProjectionMeta>,
            $(pub(super) $field: CatalogMapReadGuard<'a, $value>),*
        }

        impl<'a, A: Clone> CatalogReadGuards<'a, A> {
            pub(super) fn try_from(state: &'a CatalogState<A>) -> Option<Self> {
                Some(Self {
                    databases: state.database_map().try_read()?,
                    collections: state.collections().try_read()?,
                    namespaces: state.namespaces().try_read()?,
                    schemas: state.schemas().try_read()?,
                    projections: state.projections().try_read()?,
                    $($field: state.objects().$field.try_read()?),*
                })
            }

            pub(super) fn retained_bytes<C>(
                &self,
                controls: &C,
                owner_bytes: usize,
            ) -> Result<usize, C::Error>
            where
                C: SnapshotControls<ExpressionAttachment = A>,
            {
                let mut bytes = add(owner_bytes, arc_bytes::<CatalogRevisions, C>(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<DatabaseMeta, C>(controls)?)?;
                bytes = add(bytes, self.databases.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionMeta, C>(controls)?)?;
                bytes = add(bytes, self.collections.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<NamespaceMeta, C>(controls)?)?;
                bytes = add(bytes, self.namespaces.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionSchema, C>(controls)?)?;
                bytes = add(bytes, self.schemas.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<ProjectionMeta, C>(controls)?)?;
                bytes = add(bytes, self.projections.heap_bytes(controls)?)?;
                $(
                    bytes = add(bytes, catalog_map_arc_bytes::<$value, C>(controls)?)?;
                    bytes = add(bytes, self.$field.heap_bytes(controls)?)?;
                )*
                Ok(bytes)
            }

            pub(super) fn clone_catalog<C>(
                &self,
                revisions: Arc<CatalogRevisions>,
                controls: &C,
                observer: &mut impl FnMut(CaptureBoundary),
            ) -> Result<CatalogState<A>, C::Error>
            where
                C: SnapshotControls<ExpressionAttachment = A>,
            {
                let databases = clone_map(
                    &self.databases,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let collections = clone_map(
                    &self.collections,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let namespaces = clone_map(
                    &self.namespaces,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let schemas = clone_map(
                    &self.schemas,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let projections = clone_map(
                    &self.projections,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let mut state = CatalogState::from_snapshot_maps(
                    revisions,
                    databases,
                    collections,
                    namespaces,
                    schemas,
                    projections,
                );
                // Fields evaluate in declaration order, preserving the capture order.
                *state.objects_mut() = CatalogObjectMaps {
                    $($field: {
                        let cloned = clone_map(
                            &self.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?;
                        CatalogMap::from_map(cloned)
                    }),*
                };
                Ok(state)
            }

            pub(super) fn delta_retained_bytes<C>(
                &self,
                base: &Self,
                staged: &Self,
                controls: &C,
                owner_bytes: usize,
            ) -> Result<usize, C::Error>
            where
                C: SnapshotControls<ExpressionAttachment = A>,
            {
                let mut bytes = add(owner_bytes, arc_bytes::<CatalogRevisions, C>(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<DatabaseMeta, C>(controls)?)?;
                bytes = add(bytes, self.databases.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionMeta, C>(controls)?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.collections, &base.collections, &staged.collections, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<NamespaceMeta, C>(controls)?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.namespaces, &base.namespaces, &staged.namespaces, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionSchema, C>(controls)?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.schemas, &base.schemas, &staged.schemas, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<ProjectionMeta, C>(controls)?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(
                        &self.projections,
                        &base.projections,
                        &staged.projections,
                        controls,
                    )?,
                )?;
                $(
                    bytes = add(bytes, catalog_map_arc_bytes::<$value, C>(controls)?)?;
                    bytes = add(bytes, if is_transaction_map(stringify!($field)) {
                        delta_map_bytes(&self.$field, &base.$field, &staged.$field, controls)?
                    } else {
                        self.$field.heap_bytes(controls)?
                    })?;
                )*
                Ok(bytes)
            }

            pub(super) fn clone_catalog_delta<C>(
                &self,
                base: &Self,
                staged: &Self,
                revisions: Arc<CatalogRevisions>,
                controls: &C,
                observer: &mut impl FnMut(CaptureBoundary),
            ) -> Result<CatalogState<A>, C::Error>
            where
                C: SnapshotControls<ExpressionAttachment = A>,
            {
                let databases = clone_map(
                    &self.databases,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let collections = clone_delta_map(
                    &self.collections,
                    &base.collections,
                    &staged.collections,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let namespaces = clone_delta_map(
                    &self.namespaces,
                    &base.namespaces,
                    &staged.namespaces,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let schemas = clone_delta_map(
                    &self.schemas,
                    &base.schemas,
                    &staged.schemas,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let projections = clone_delta_map(
                    &self.projections,
                    &base.projections,
                    &staged.projections,
                    controls,
                    || observer(CaptureBoundary::MapCloned),
                )?;
                let mut state = CatalogState::from_snapshot_maps(
                    revisions,
                    databases,
                    collections,
                    namespaces,
                    schemas,
                    projections,
                );
                // Fields evaluate in declaration order, preserving the capture order.
                *state.objects_mut() = CatalogObjectMaps {
                    $($field: if is_transaction_map(stringify!($field)) {
                        CatalogMap::from_map(clone_delta_map(
                            &self.$field,
                            &base.$field,
                            &staged.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?)
                    } else {
                        CatalogMap::from_map(clone_map(
                            &self.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?)
                    }),*
                };
                Ok(state)
            }

            pub(super) fn matches_transaction_maps<C>(
                &self,
                other: &Self,
                controls: &C,
            ) -> Result<bool, C::Error>
            where
                C: SnapshotControls<ExpressionAttachment = A>,
            {
                if !self.collections.exact_eq(&other.collections, controls)? {
                    return Ok(false);
                }
                if !self.namespaces.exact_eq(&other.namespaces, controls)? {
                    return Ok(false);
                }
                if !self.schemas.exact_eq(&other.schemas, controls)? {
                    return Ok(false);
                }
                if !self.projections.exact_eq(&other.projections, controls)? {
                    return Ok(false);
                }
                $(
                    if is_transaction_map(stringify!($field)) {
                        let equal = if stringify!($field) == "sequences" {
                            sequence_definitions_exact_eq(
                                &self.sequences,
                                &other.sequences,
                                controls,
                            )?
                        } else {
                            self.$field.exact_eq(&other.$field, controls)?
                        };
                        if !equal { return Ok(false); }
                    }
                )*
                controls.check_interruption()?;
                Ok(true)
            }
        }
    };
}

catalog_maps! {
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
