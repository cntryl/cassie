//! Publication dependencies of a single database's staged catalog.

use super::CatalogReadGuards;
use crate::snapshot::{matches_map, name_may_belong_to, ExactMetadataEq, SnapshotControls};

/// Visits every map installed by `Catalog::publish_transaction_snapshot`.
///
/// Ordinary relation keys are canonical paths; maps with decorated keys use the record's owner
/// rather than parsing the key. The engine publishes and captures through this list, so it stays
/// exported beside the comparison that checks the same maps.
#[doc(hidden)]
#[macro_export]
macro_rules! transaction_maps {
    ($visit:ident, $database:expr, $family:expr) => {
        $crate::table_maps!($visit, $database);
        let relation = |key: &str| $crate::snapshot::name_may_belong_to(key, $database, false);
        $visit!(composite_types, |_, record| relation(&record.name));
        $visit!(domain_types, |_, record| relation(&record.name));
        $visit!(enum_types, |_, record| relation(&record.name));
        $visit!(property_graphs, |_, record| relation(&record.name));
        $visit!(views, |_, record| relation(&record.name));
        $visit!(rollups, |_, record| relation(&record.name));
        $visit!(retention_policies, |_, record| relation(&record.name));
        $visit!(namespaces, |key, _| $crate::snapshot::name_may_belong_to(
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
/// Visits the relation-scoped maps written by `CREATE TABLE` publication.
#[doc(hidden)]
#[macro_export]
macro_rules! table_maps {
    ($visit:ident, $database:expr) => {
        let relation = |key: &str| $crate::snapshot::name_may_belong_to(key, $database, false);
        $visit!(collections, |key, _| relation(key));
        $visit!(schemas, |key, _| relation(key));
        $visit!(constraints, |key, _| relation(key));
        $visit!(projections, |key, _| relation(key));
        $visit!(cardinality, |key, _| relation(key));
        $visit!(indexes, |_, record| relation(&record.collection));
        $visit!(
            sequences,
            |key, _| relation(key),
            $crate::snapshot::sequence_definition_exact_eq
        );
    };
}

impl<A: Clone> CatalogReadGuards<'_, A> {
    pub(super) fn matches_database_transaction_maps<C>(
        &self,
        other: &Self,
        database: &str,
        check_shared_dependencies: bool,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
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
