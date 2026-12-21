//! Typed in-memory catalog state shared with the engine's transaction coordinator.

pub mod capture;
mod map;
mod objects;
mod stored_names;

#[cfg(test)]
mod tests;

pub use map::{CatalogMap, CatalogMapReadGuard, CatalogMapWeak, CatalogMapWriteGuard};
pub use objects::CatalogObjectMaps;
pub use stored_names::{matching_names, stored_name};

use std::collections::HashMap;
use std::sync::Arc;

use cassie_core::catalog::scope::DatabaseMeta;
use cassie_core::catalog::storage_metadata::{CollectionMeta, NamespaceMeta};
use cassie_sql::catalog_declarations::ProjectionMeta;

use crate::{CatalogRevisions, CollectionSchema};

/// Typed metadata maps and revisions owned by the catalog subsystem.
///
/// The engine owns transaction boundaries and publication. This state keeps
/// database, relation, namespace, schema, and projection records, their
/// synchronization, and the revisions used by derived catalog metadata.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct CatalogState<A = ()> {
    /// Every map handle behind one allocation, so cloning a state is one
    /// reference-count increment rather than one per map.
    maps: Arc<StateMaps<A>>,
    revisions: Arc<CatalogRevisions>,
}

#[derive(Debug)]
struct StateMaps<A> {
    databases: CatalogMap<DatabaseMeta>,
    collections: CatalogMap<CollectionMeta>,
    namespaces: CatalogMap<NamespaceMeta>,
    schemas: CatalogMap<CollectionSchema>,
    projections: CatalogMap<ProjectionMeta>,
    objects: CatalogObjectMaps<A>,
}

impl<A> Clone for StateMaps<A> {
    fn clone(&self) -> Self {
        Self {
            databases: self.databases.clone(),
            collections: self.collections.clone(),
            namespaces: self.namespaces.clone(),
            schemas: self.schemas.clone(),
            projections: self.projections.clone(),
            objects: self.objects.clone(),
        }
    }
}

impl<A: Clone> Default for CatalogState<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Clone> CatalogState<A> {
    /// Creates an empty catalog state with an independent revision owner.
    #[must_use]
    pub fn new() -> Self {
        Self {
            maps: Arc::new(StateMaps {
                databases: CatalogMap::new(),
                collections: CatalogMap::new(),
                namespaces: CatalogMap::new(),
                schemas: CatalogMap::new(),
                projections: CatalogMap::new(),
                objects: CatalogObjectMaps::default(),
            }),
            revisions: Arc::new(CatalogRevisions::default()),
        }
    }

    /// Reconstructs map state around a detached revision owner.
    #[doc(hidden)]
    #[must_use]
    pub fn from_snapshot_maps(
        revisions: Arc<CatalogRevisions>,
        databases: HashMap<String, DatabaseMeta>,
        collections: HashMap<String, CollectionMeta>,
        namespaces: HashMap<String, NamespaceMeta>,
        schemas: HashMap<String, CollectionSchema>,
        projections: HashMap<String, ProjectionMeta>,
    ) -> Self {
        Self {
            maps: Arc::new(StateMaps {
                databases: CatalogMap::from_map(databases),
                collections: CatalogMap::from_map(collections),
                namespaces: CatalogMap::from_map(namespaces),
                schemas: CatalogMap::from_map(schemas),
                projections: CatalogMap::from_map(projections),
                objects: CatalogObjectMaps::default(),
            }),
            revisions,
        }
    }

    /// Returns the database map without exposing its lock.
    #[must_use]
    pub fn database_map(&self) -> &CatalogMap<DatabaseMeta> {
        &self.maps.databases
    }

    /// Returns the collection map without exposing its lock.
    #[must_use]
    pub fn collections(&self) -> &CatalogMap<CollectionMeta> {
        &self.maps.collections
    }

    /// Returns the namespace map without exposing its lock.
    #[must_use]
    pub fn namespaces(&self) -> &CatalogMap<NamespaceMeta> {
        &self.maps.namespaces
    }

    /// Returns the schema map without exposing its lock.
    #[must_use]
    pub fn schemas(&self) -> &CatalogMap<CollectionSchema> {
        &self.maps.schemas
    }

    /// Returns the projection map without exposing its lock.
    #[must_use]
    pub fn projections(&self) -> &CatalogMap<ProjectionMeta> {
        &self.maps.projections
    }

    /// Registers database metadata and advances the catalog binding revision.
    pub fn register_database(&self, database: DatabaseMeta) {
        self.maps
            .databases
            .write()
            .insert(database.name.clone(), database);
        self.bump_catalog_revision();
    }

    /// Removes database metadata and advances the catalog binding revision.
    pub fn unregister_database(&self, name: &str) {
        self.maps.databases.write().remove(name);
        self.bump_catalog_revision();
    }

    /// Returns the exact stored database record, if present.
    #[must_use]
    pub fn get_database(&self, name: &str) -> Option<DatabaseMeta> {
        self.maps.databases.read().get(name).cloned()
    }

    /// Reports whether the exact database key is present.
    #[must_use]
    pub fn database_exists(&self, name: &str) -> bool {
        self.maps.databases.read().contains_key(name)
    }

    /// Returns database records in the established case-insensitive name order.
    #[must_use]
    pub fn list_databases(&self) -> Vec<DatabaseMeta> {
        let mut databases = self
            .maps
            .databases
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        databases.sort_by_key(|database| database.name.to_ascii_lowercase());
        databases
    }

    /// Whether `other` reads and publishes through the very maps and revision
    /// owner of this state, so assigning a clone of it would change nothing.
    #[must_use]
    pub fn shares_state_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.revisions, &other.revisions)
            && (Arc::ptr_eq(&self.maps, &other.maps)
                || (self.maps.databases.ptr_eq(&other.maps.databases)
                    && self.maps.collections.ptr_eq(&other.maps.collections)
                    && self.maps.namespaces.ptr_eq(&other.maps.namespaces)
                    && self.maps.schemas.ptr_eq(&other.maps.schemas)
                    && self.maps.projections.ptr_eq(&other.maps.projections)
                    && self.maps.objects.ptr_eq(&other.maps.objects)))
    }

    /// Returns the current catalog publication revision.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.revisions.version()
    }

    /// Returns the revision owner used by this catalog state.
    #[must_use]
    pub fn revisions(&self) -> &CatalogRevisions {
        &self.revisions
    }

    /// Creates a detached revision owner at `version`.
    #[doc(hidden)]
    #[must_use]
    pub fn detached_revisions_at(&self, version: u64) -> Arc<CatalogRevisions> {
        Arc::new(self.revisions.detached_at(version))
    }

    /// Returns the current revision used by derived catalog metadata.
    #[must_use]
    pub fn binding_revision(&self) -> u64 {
        self.revisions.binding_revision()
    }

    /// Advances both the catalog binding and publication revisions.
    pub fn bump_catalog_revision(&self) {
        self.revisions.bump_catalog_revision();
    }

    /// Advances only the catalog publication revision.
    pub fn bump_maintenance_revision(&self) {
        self.revisions.bump_maintenance_revision();
    }

    /// Returns a shallow clone with an independent derived-metadata revision owner.
    #[must_use]
    pub fn detached_revision_owner(&self, version: u64) -> Self {
        Self {
            maps: Arc::clone(&self.maps),
            revisions: self.detached_revisions_at(version),
        }
    }

    /// Returns detached transaction snapshots of all catalog-owned maps.
    #[must_use]
    pub fn detached_at(&self, version: u64) -> Self {
        Self {
            maps: Arc::new(StateMaps {
                databases: self.maps.databases.detached_clone(),
                collections: self.maps.collections.detached_clone(),
                namespaces: self.maps.namespaces.detached_clone(),
                schemas: self.maps.schemas.detached_clone(),
                projections: self.maps.projections.detached_clone(),
                objects: self.maps.objects.detached_clone(),
            }),
            revisions: self.detached_revisions_at(version),
        }
    }

    /// Returns a table snapshot that shares read-only metadata and forks the maps
    /// a guarded table statement writes: relations, schemas, projections,
    /// constraints, cardinality, indexes and sequences.
    #[must_use]
    pub fn fork_guarded_table_snapshot(&self, version: u64) -> Self {
        let maps = &self.maps;
        Self {
            maps: Arc::new(StateMaps {
                databases: maps.databases.clone(),
                collections: maps.collections.detached_clone(),
                namespaces: maps.namespaces.clone(),
                schemas: maps.schemas.detached_clone(),
                projections: maps.projections.detached_clone(),
                objects: CatalogObjectMaps {
                    constraints: maps.objects.constraints.detached_clone(),
                    cardinality: maps.objects.cardinality.detached_clone(),
                    indexes: maps.objects.indexes.detached_clone(),
                    sequences: maps.objects.sequences.detached_clone(),
                    ..maps.objects.clone()
                },
            }),
            revisions: self.detached_revisions_at(version),
        }
    }

    /// Replaces the database map owned by this state value.
    pub fn replace_database_map(&mut self, databases: HashMap<String, DatabaseMeta>) {
        Arc::make_mut(&mut self.maps).databases = CatalogMap::from_map(databases);
    }

    /// Replaces the collection map owned by this state value.
    pub fn replace_collection_map(&mut self, collections: HashMap<String, CollectionMeta>) {
        Arc::make_mut(&mut self.maps).collections = CatalogMap::from_map(collections);
    }

    /// Replaces the namespace map owned by this state value.
    pub fn replace_namespace_map(&mut self, namespaces: HashMap<String, NamespaceMeta>) {
        Arc::make_mut(&mut self.maps).namespaces = CatalogMap::from_map(namespaces);
    }

    /// Replaces the schema map owned by this state value.
    pub fn replace_schema_map(&mut self, schemas: HashMap<String, CollectionSchema>) {
        Arc::make_mut(&mut self.maps).schemas = CatalogMap::from_map(schemas);
    }

    /// Replaces the projection map owned by this state value.
    pub fn replace_projection_map(&mut self, projections: HashMap<String, ProjectionMeta>) {
        Arc::make_mut(&mut self.maps).projections = CatalogMap::from_map(projections);
    }

    /// Returns the stored-object maps for reading and writing their entries.
    #[must_use]
    pub fn objects(&self) -> &CatalogObjectMaps<A> {
        &self.maps.objects
    }

    /// Returns the stored-object maps so a snapshot can replace whole maps.
    pub fn objects_mut(&mut self) -> &mut CatalogObjectMaps<A> {
        &mut Arc::make_mut(&mut self.maps).objects
    }

    /// Reports whether this and another state value share their schema backing.
    #[must_use]
    pub fn shares_schema_backing_with(&self, other: &Self) -> bool {
        self.maps.schemas.shares_backing_with(&other.maps.schemas)
    }
}
