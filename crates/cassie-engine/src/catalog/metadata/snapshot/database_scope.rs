//! Publication dependencies of a single database's staged catalog.

use super::{Catalog, CatalogReadGuards};
use crate::app::CassieError;
use crate::catalog::DatabaseMeta;
use crate::runtime::QueryExecutionControls;
use cassie_catalog::snapshot::{
    filtered_map, matches_map, name_may_belong_to, replace_map, sequence_definition_exact_eq,
    ExactMetadataEq,
};

// These are the maps installed by Catalog::publish_transaction_snapshot.
// Ordinary relation keys are canonical paths; maps with decorated keys use
// the record's owner rather than parsing its key.
macro_rules! transaction_maps {
    ($visit:ident, $database:expr, $family:expr) => {
        table_maps!($visit, $database);
        let relation = |key: &str| name_may_belong_to(key, $database, false);
        $visit!(composite_types, |_, record| relation(&record.name));
        $visit!(domain_types, |_, record| relation(&record.name));
        $visit!(enum_types, |_, record| relation(&record.name));
        $visit!(property_graphs, |_, record| relation(&record.name));
        $visit!(views, |_, record| relation(&record.name));
        $visit!(rollups, |_, record| relation(&record.name));
        $visit!(retention_policies, |_, record| relation(&record.name));
        $visit!(namespaces, |key, _| name_may_belong_to(
            key, $database, true
        ));
        $visit!(vector_indexes, |_, record| relation(&record.collection));
        $visit!(extensions, |_, record| record.database == $database);
        $visit!(object_comments, |_, record| record
            .address
            .database
            .eq_ignore_ascii_case($database));
        $visit!(role_object_grants, |_, record| record.database_family
            == $family);
    };
}

// CREATE TABLE without LIKE or AS writes these maps. Its descriptors for
// namespaces, custom types, routines and other objects are read-only.
macro_rules! table_maps {
    ($visit:ident, $database:expr) => {
        let relation = |key: &str| name_may_belong_to(key, $database, false);
        $visit!(collections, |key, _| relation(key));
        $visit!(schemas, |key, _| relation(key));
        $visit!(constraints, |key, _| relation(key));
        $visit!(projections, |key, _| relation(key));
        $visit!(cardinality, |key, _| relation(key));
        $visit!(indexes, |_, record| relation(&record.collection));
        $visit!(
            sequences,
            |key, _| relation(key),
            sequence_definition_exact_eq
        );
    };
}

impl CatalogReadGuards<'_> {
    pub(super) fn matches_database_transaction_maps(
        &self,
        other: &Self,
        database: &str,
        check_shared_dependencies: bool,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        let owner = self.databases.get(database);
        if owner != other.databases.get(database) {
            return Ok(false);
        }
        let Some(owner) = owner else {
            return Ok(
                !check_shared_dependencies && self.matches_transaction_maps(other, controls)?
            );
        };

        macro_rules! check {
            ($field:ident, $include:expr) => {
                check!($field, $include, ExactMetadataEq::exact_eq);
            };
            ($field:ident, $include:expr, $equal:path) => {
                if !matches_map(&self.$field, &other.$field, $include, $equal, controls)? {
                    return Ok(false);
                }
            };
        }
        transaction_maps!(check, database, owner.physical_family.as_str());
        if check_shared_dependencies {
            // Routines can be bound by other DDL, and roles are server-wide.
            check!(functions, |_, record| name_may_belong_to(
                &record.name,
                database,
                false
            ));
            check!(procedures, |_, record| name_may_belong_to(
                &record.name,
                database,
                false
            ));
            if !self.roles.exact_eq(&other.roles, controls)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Catalog {
    /// Captures only the metadata consulted by database publication validation.
    pub(crate) fn detached_database_transaction_base(&self, owner: &DatabaseMeta) -> Self {
        let mut snapshot = self.clone();
        snapshot.state = self.state.detached_revision_owner(self.version());
        macro_rules! capture {
            (databases, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_database_map(filtered_map(
                    &self.state.database_map().read(),
                    $include,
                ));
            };
            (collections, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_collection_map(filtered_map(
                    &self.state.collections().read(),
                    $include,
                ));
            };
            (namespaces, $include:expr $(, $equal:path)?) => {
                snapshot
                    .state
                    .replace_namespace_map(filtered_map(&self.state.namespaces().read(), $include));
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                snapshot
                    .state
                    .replace_schema_map(filtered_map(&self.state.schemas().read(), $include));
            };
            (projections, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_projection_map(filtered_map(
                    &self.state.projections().read(),
                    $include,
                ));
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                snapshot.$field = std::sync::Arc::new(parking_lot::RwLock::new(filtered_map(
                    &self.$field.read(),
                    $include,
                )));
            };
        }
        let database = owner.name.as_str();
        transaction_maps!(capture, database, owner.physical_family.as_str());
        capture!(functions, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        capture!(procedures, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        capture!(roles, |_, _| true);
        capture!(databases, |_, _| true);
        snapshot
    }

    pub(crate) fn fork_guarded_table_snapshot(&self) -> Self {
        let mut snapshot = self.clone();
        snapshot.state = self.state.fork_guarded_table_snapshot(self.version());
        macro_rules! fork {
            ($field:ident) => {
                snapshot.$field =
                    std::sync::Arc::new(parking_lot::RwLock::new(self.$field.read().clone()));
            };
        }
        // Every map modified by this statement is already scoped in the base.
        fork!(constraints);
        fork!(cardinality);
        fork!(indexes);
        fork!(sequences);
        snapshot
    }

    /// Installs the known owner only. The caller holds the engine publication
    /// guard and storage owner guard spanning the durable commit.
    pub(crate) fn publish_guarded_table_snapshot(&self, staged: &Self, owner: &DatabaseMeta) {
        macro_rules! publish {
            (collections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.collections().write(),
                    &staged.state.collections().read(),
                    $include,
                );
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.schemas().write(),
                    &staged.state.schemas().read(),
                    $include,
                );
            };
            (projections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.projections().write(),
                    &staged.state.projections().read(),
                    $include,
                );
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                replace_map(&mut self.$field.write(), &staged.$field.read(), $include);
            };
        }
        table_maps!(publish, owner.name.as_str());
        self.bump_version();
    }

    pub(crate) fn publish_database_transaction_snapshot(
        &self,
        staged: &Self,
        owner: &DatabaseMeta,
    ) {
        staged.clear_uncommitted_enum_labels();
        macro_rules! publish {
            (collections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.collections().write(),
                    &staged.state.collections().read(),
                    $include,
                );
            };
            (namespaces, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.namespaces().write(),
                    &staged.state.namespaces().read(),
                    $include,
                );
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.schemas().write(),
                    &staged.state.schemas().read(),
                    $include,
                );
            };
            (projections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.projections().write(),
                    &staged.state.projections().read(),
                    $include,
                );
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                replace_map(&mut self.$field.write(), &staged.$field.read(), $include);
            };
        }
        transaction_maps!(publish, owner.name.as_str(), owner.physical_family.as_str());
        self.bump_version();
    }
}
