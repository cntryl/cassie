//! Retained SQL catalog rows and their transaction-owned query-memory lease.

use std::alloc::Layout;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use parking_lot::{RwLock, RwLockReadGuard};

use crate::app::CassieError;
use crate::catalog::{CollectionMeta, DatabaseMeta, NamespaceMeta, ProjectionMeta};
use crate::executor::retained_memory::add;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use cassie_catalog::snapshot::{
    clone_delta_map, clone_map, delta_map_bytes, sequence_definitions_exact_eq, ExactMetadataEq,
    HeapBytes, SnapshotControls,
};
use cassie_catalog::state::{CatalogMap, CatalogMapReadGuard, CatalogState};
use cassie_catalog::CollectionSchema;

use super::{Catalog, CatalogRevisions};

mod database_scope;
mod ddl_rebase;
mod delta;
mod projection_staleness;
mod row_wait;
use delta::is_transaction_map;

impl SnapshotControls for QueryExecutionControls {
    type Error = CassieError;
    type ExpressionAttachment = crate::sql::SubqueryOutcome;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        QueryExecutionControls::check_interruption(self)
    }

    fn expression_clone_bytes(
        &self,
        expression: &cassie_sql::ast::Expr<Self::ExpressionAttachment>,
    ) -> Result<usize, Self::Error> {
        crate::sql::parse_analysis::expression_clone_bytes(expression, 0, self)
    }

    fn delta_map_allocation_error(&self, error: std::collections::TryReserveError) -> Self::Error {
        CassieError::ResourceLimit(format!("unable to allocate catalog delta map: {error}"))
    }
}

pub(crate) struct ControlledCatalogSnapshot {
    catalog: Catalog,
    memory: QueryMemoryReservation,
}

impl ControlledCatalogSnapshot {
    pub(crate) const fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub(crate) const fn accounted_bytes(&self) -> usize {
        self.memory.bytes()
    }
}

impl fmt::Debug for ControlledCatalogSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlledCatalogSnapshot")
            .field("version", &self.catalog.version())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureBoundary {
    WaitingForLocks,
    BeforeClone,
    MapCloned,
}

impl Catalog {
    /// Creates a private catalog view for one explicit transaction.
    #[must_use]
    pub(crate) fn detached_transaction_snapshot(&self) -> Self {
        self.detached_transaction_snapshot_at(self.version())
    }

    pub(crate) fn detached_transaction_snapshot_at(&self, version: u64) -> Self {
        let databases = self.state.database_map().cloned_entries();
        let collections = self.state.collections().cloned_entries();
        let namespaces = self.state.namespaces().cloned_entries();
        let schemas = self.state.schemas().cloned_entries();
        let projections = self.state.projections().cloned_entries();
        Self {
            state: CatalogState::from_snapshot_maps(
                self.detached_revisions_at(version),
                databases,
                collections,
                namespaces,
                schemas,
                projections,
            ),
            constraints: Arc::new(RwLock::new(self.constraints.read().clone())),
            indexes: Arc::new(RwLock::new(self.indexes.read().clone())),
            property_graphs: Arc::new(RwLock::new(self.property_graphs.read().clone())),
            functions: Arc::new(RwLock::new(self.functions.read().clone())),
            procedures: Arc::new(RwLock::new(self.procedures.read().clone())),
            extensions: Arc::new(RwLock::new(self.extensions.read().clone())),
            composite_types: Arc::new(RwLock::new(self.composite_types.read().clone())),
            domain_types: Arc::new(RwLock::new(self.domain_types.read().clone())),
            enum_types: Arc::new(RwLock::new(self.enum_types.read().clone())),
            views: Arc::new(RwLock::new(self.views.read().clone())),
            roles: Arc::new(RwLock::new(self.roles.read().clone())),
            sequences: Arc::new(RwLock::new(self.sequences.read().clone())),
            rollups: Arc::new(RwLock::new(self.rollups.read().clone())),
            retention_policies: Arc::new(RwLock::new(self.retention_policies.read().clone())),
            vector_indexes: Arc::new(RwLock::new(self.vector_indexes.read().clone())),
            cardinality: Arc::new(RwLock::new(self.cardinality.read().clone())),
            projection_comparison_reports: Arc::new(RwLock::new(
                self.projection_comparison_reports.read().clone(),
            )),
            projection_consistency_reports: Arc::new(RwLock::new(
                self.projection_consistency_reports.read().clone(),
            )),
            projection_repair_reports: Arc::new(RwLock::new(
                self.projection_repair_reports.read().clone(),
            )),
            operational_assignments: Arc::new(RwLock::new(
                self.operational_assignments.read().clone(),
            )),
            maintenance_debts: Arc::new(RwLock::new(self.maintenance_debts.read().clone())),
            object_comments: Arc::new(RwLock::new(self.object_comments.read().clone())),
            role_object_grants: Arc::new(RwLock::new(self.role_object_grants.read().clone())),
        }
    }

    /// The caller holds the catalog publication write guard before entering its
    /// normal query-bound read scope. Names, descriptors and authorization remain
    /// live; this detached owner supplies the transaction's SQL catalog rows.
    pub(crate) fn snapshot_with_controls(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        self.snapshot_with_observer(controls, |_| {})
    }

    fn snapshot_with_observer(
        &self,
        controls: &QueryExecutionControls,
        mut observer: impl FnMut(CaptureBoundary),
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        let guards = loop {
            controls.check_interruption()?;
            if let Some(guards) = CatalogReadGuards::try_from(self) {
                break guards;
            }
            // Never hold a subset while blocking on another map: existing
            // catalog writers can acquire multiple maps in different orders.
            observer(CaptureBoundary::WaitingForLocks);
            controls.check_interruption()?;
            std::thread::yield_now();
        };
        let bytes = guards.retained_bytes(controls)?;
        let memory = controls.reserve_query_memory(bytes)?;
        observer(CaptureBoundary::BeforeClone);
        controls.check_interruption()?;
        let catalog = guards.clone_catalog(
            self.detached_revisions_at(self.version()),
            controls,
            &mut observer,
        )?;
        let owner = Arc::new(ControlledCatalogSnapshot { catalog, memory });
        controls.check_interruption()?;
        Ok(owner)
    }
}

fn arc_bytes<T>() -> Result<usize, CassieError> {
    Layout::new::<[usize; 2]>()
        .extend(Layout::new::<T>())
        .map(|(layout, _)| layout.pad_to_align().size())
        .map_err(|_| CassieError::ResourceLimit("catalog snapshot layout overflow".to_owned()))
}

fn catalog_map_arc_bytes<T>() -> Result<usize, CassieError> {
    CatalogMap::<T>::retained_allocation_bytes()
        .map_err(|_| CassieError::ResourceLimit("catalog snapshot layout overflow".to_owned()))
}

macro_rules! catalog_maps {
    ($($field:ident: $value:ty),* $(,)?) => {
        struct CatalogReadGuards<'a> {
            databases: CatalogMapReadGuard<'a, DatabaseMeta>,
            collections: CatalogMapReadGuard<'a, CollectionMeta>,
            namespaces: CatalogMapReadGuard<'a, NamespaceMeta>,
            schemas: CatalogMapReadGuard<'a, CollectionSchema>,
            projections: CatalogMapReadGuard<'a, ProjectionMeta>,
            $($field: RwLockReadGuard<'a, HashMap<String, $value>>),*
        }

        impl<'a> CatalogReadGuards<'a> {
            fn try_from(catalog: &'a Catalog) -> Option<Self> {
                Some(Self {
                    databases: catalog.state.database_map().try_read()?,
                    collections: catalog.state.collections().try_read()?,
                    namespaces: catalog.state.namespaces().try_read()?,
                    schemas: catalog.state.schemas().try_read()?,
                    projections: catalog.state.projections().try_read()?,
                    $($field: catalog.$field.try_read()?),*
                })
            }

            fn retained_bytes(&self, controls: &QueryExecutionControls) -> Result<usize, CassieError> {
                let mut bytes = add(
                    arc_bytes::<ControlledCatalogSnapshot>()?,
                    arc_bytes::<CatalogRevisions>()?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<DatabaseMeta>()?)?;
                bytes = add(bytes, self.databases.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionMeta>()?)?;
                bytes = add(bytes, self.collections.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<NamespaceMeta>()?)?;
                bytes = add(bytes, self.namespaces.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionSchema>()?)?;
                bytes = add(bytes, self.schemas.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<ProjectionMeta>()?)?;
                bytes = add(bytes, self.projections.heap_bytes(controls)?)?;
                $(
                    bytes = add(bytes, arc_bytes::<RwLock<HashMap<String, $value>>>()?)?;
                    bytes = add(bytes, self.$field.heap_bytes(controls)?)?;
                )*
                Ok(bytes)
            }

            fn clone_catalog(
                &self,
                revisions: Arc<CatalogRevisions>,
                controls: &QueryExecutionControls,
                observer: &mut impl FnMut(CaptureBoundary),
            ) -> Result<Catalog, CassieError> {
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
                Ok(Catalog {
                    state: CatalogState::from_snapshot_maps(
                        revisions,
                        databases,
                        collections,
                        namespaces,
                        schemas,
                        projections,
                    ),
                    $($field: {
                        let cloned = clone_map(
                            &self.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?;
                        Arc::new(RwLock::new(cloned))
                    }),*
                })
            }

            fn delta_retained_bytes(
                &self,
                base: &Self,
                staged: &Self,
                controls: &QueryExecutionControls,
            ) -> Result<usize, CassieError> {
                let mut bytes = add(
                    arc_bytes::<ControlledCatalogSnapshot>()?,
                    arc_bytes::<CatalogRevisions>()?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<DatabaseMeta>()?)?;
                bytes = add(bytes, self.databases.heap_bytes(controls)?)?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionMeta>()?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.collections, &base.collections, &staged.collections, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<NamespaceMeta>()?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.namespaces, &base.namespaces, &staged.namespaces, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<CollectionSchema>()?)?;
                bytes = add(
                    bytes,
                    delta_map_bytes(&self.schemas, &base.schemas, &staged.schemas, controls)?,
                )?;
                bytes = add(bytes, catalog_map_arc_bytes::<ProjectionMeta>()?)?;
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
                    bytes = add(bytes, arc_bytes::<RwLock<HashMap<String, $value>>>()?)?;
                    bytes = add(bytes, if is_transaction_map(stringify!($field)) {
                        delta_map_bytes(&self.$field, &base.$field, &staged.$field, controls)?
                    } else {
                        self.$field.heap_bytes(controls)?
                    })?;
                )*
                Ok(bytes)
            }

            fn clone_catalog_delta(
                &self,
                base: &Self,
                staged: &Self,
                revisions: Arc<CatalogRevisions>,
                controls: &QueryExecutionControls,
                observer: &mut impl FnMut(CaptureBoundary),
            ) -> Result<Catalog, CassieError> {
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
                Ok(Catalog {
                    state: CatalogState::from_snapshot_maps(
                        revisions,
                        databases,
                        collections,
                        namespaces,
                        schemas,
                        projections,
                    ),
                    $($field: if is_transaction_map(stringify!($field)) {
                        Arc::new(RwLock::new(clone_delta_map(
                            &self.$field,
                            &base.$field,
                            &staged.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?))
                    } else {
                        Arc::new(RwLock::new(clone_map(
                            &self.$field,
                            controls,
                            || observer(CaptureBoundary::MapCloned),
                        )?))
                    }),*
                })
            }

            fn matches_transaction_maps(
                &self,
                other: &Self,
                controls: &QueryExecutionControls,
            ) -> Result<bool, CassieError> {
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
    constraints: Vec<crate::catalog::FieldConstraint>,
    indexes: crate::catalog::IndexMeta,
    property_graphs: crate::catalog::PropertyGraphMeta,
    functions: crate::catalog::FunctionMeta,
    procedures: crate::catalog::ProcedureMeta,
    extensions: crate::catalog::ExtensionMeta,
    composite_types: crate::catalog::CompositeTypeMeta,
    domain_types: crate::catalog::DomainTypeMeta,
    enum_types: crate::catalog::EnumTypeMeta,
    views: crate::catalog::ViewMeta,
    roles: crate::catalog::RoleMeta,
    sequences: crate::catalog::SequenceMeta,
    rollups: crate::catalog::RollupMeta,
    retention_policies: crate::catalog::RetentionPolicyMeta,
    vector_indexes: crate::embeddings::VectorIndexRecord,
    cardinality: crate::catalog::CollectionCardinalityStats,
    projection_comparison_reports: crate::catalog::ProjectionComparisonReportMeta,
    projection_consistency_reports: crate::catalog::ProjectionConsistencyReportMeta,
    projection_repair_reports: crate::catalog::ProjectionRepairReportMeta,
    operational_assignments: crate::catalog::OperationalAssignmentMeta,
    maintenance_debts: crate::catalog::MaintenanceDebtMeta,
    object_comments: crate::catalog::ObjectCommentMeta,
    role_object_grants: crate::catalog::RoleObjectGrantMeta,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod delta_tests;
