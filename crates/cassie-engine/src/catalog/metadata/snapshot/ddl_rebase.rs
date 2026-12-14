//! Conflict scopes for ordinary transactional table and schema publication.

use std::collections::{BTreeSet, HashMap};

use super::database_scope::{matches_map, name_may_belong_to};
use super::{sequence_definition_exact_eq, Catalog, CatalogReadGuards, ExactMetadataEq};
use crate::app::CassieError;
use crate::catalog::scope::{RelationId, SchemaId};
use crate::catalog::{DatabaseMeta, FieldConstraint};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

impl Catalog {
    /// The scoped base and both candidate catalogs are stable while the caller
    /// owns the publication gates. Cases with untracked dependencies keep the
    /// original database-wide conflict boundary.
    pub(crate) fn can_rebase_table_publication(
        &self,
        base: &Self,
        staged: &Self,
        owner: &DatabaseMeta,
        row_collections: &[String],
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        let (live, base, staged) = loop {
            controls.check_interruption()?;
            if let (Some(live), Some(base), Some(staged)) = (
                CatalogReadGuards::try_from(self),
                CatalogReadGuards::try_from(base),
                CatalogReadGuards::try_from(staged),
            ) {
                break (live, base, staged);
            }
            std::thread::yield_now();
        };
        let mut pending = PublicationScope::new(controls)?;
        let mut published = PublicationScope::new(controls)?;
        if !base.collect_table_changes(&staged, owner, controls, &mut pending)?
            || !base.collect_table_changes(&live, owner, controls, &mut published)?
            || pending.changed.is_empty()
        {
            return Ok(false);
        }
        for collection in row_collections {
            controls.check_interruption()?;
            if !pending.record_relation(collection, false)? {
                return Ok(false);
            }
        }
        Ok(pending.changed.is_disjoint(&published.dependencies)
            && published.changed.is_disjoint(&pending.dependencies)
            && staged.new_index_oids_are_free(&base, &live, controls)?)
    }
}

impl CatalogReadGuards<'_> {
    /// Whether every index this transaction added keeps its OID over `live`.
    /// Each block chose its index OIDs against its own base; a rebase must
    /// not publish two indexes under one OID, so such a block retries.
    fn new_index_oids_are_free(
        &self,
        base: &Self,
        live: &Self,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        for (key, index) in &*self.indexes {
            controls.check_interruption()?;
            if base.indexes.contains_key(key) {
                continue;
            }
            let Some(oid) = index.catalog_oid() else {
                continue;
            };
            if live
                .indexes
                .iter()
                .any(|(other, published)| other != key && published.catalog_oid() == Some(oid))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
#[path = "ddl_rebase_tests.rs"]
mod tests;

struct PublicationScope {
    changed: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    memory: QueryMemoryReservation,
}

impl PublicationScope {
    fn new(controls: &QueryExecutionControls) -> Result<Self, CassieError> {
        Ok(Self {
            changed: BTreeSet::new(),
            dependencies: BTreeSet::new(),
            memory: controls.reserve_query_memory(0)?,
        })
    }

    fn record(&mut self, schema: &SchemaId, changed: bool) -> Result<bool, CassieError> {
        let schema = schema.canonical_name();
        Self::insert(&mut self.dependencies, &schema, &mut self.memory)?;
        if changed {
            Self::insert(&mut self.changed, &schema, &mut self.memory)?;
        }
        Ok(true)
    }

    fn insert(
        set: &mut BTreeSet<String>,
        schema: &str,
        memory: &mut QueryMemoryReservation,
    ) -> Result<(), CassieError> {
        if !set.contains(schema) {
            memory.try_grow(
                crate::runtime::accounted::json::JSON_MAP_ENTRY_BYTES.saturating_add(schema.len()),
            )?;
            set.insert(schema.to_owned());
        }
        Ok(())
    }

    fn record_relation(&mut self, name: &str, changed: bool) -> Result<bool, CassieError> {
        match RelationId::parse_canonical(name) {
            Some(relation) => self.record(&relation.schema_id(), changed),
            // Embedded catalog keys without a canonical scope cannot be
            // classified as independent SQL changes.
            None => Ok(false),
        }
    }

    fn record_constraints(&mut self, constraints: &[FieldConstraint]) -> Result<bool, CassieError> {
        for constraint in constraints {
            // A table CHECK admits no subquery or function call, so beyond
            // its own row it can name only types, which every rebase compares
            // database-wide. Defaults are classified by form.
            if !default_names_no_objects(constraint) {
                return Ok(false);
            }
            for relation in [&constraint.references_table, &constraint.default_sequence]
                .into_iter()
                .flatten()
            {
                if !self.record_relation(relation, false)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Whether a column default reads nothing but its own sequence, which the
/// caller records: the parser stores only these closed forms.
fn default_names_no_objects(constraint: &FieldConstraint) -> bool {
    let Some(expression) = constraint.default_expression.as_deref() else {
        return true;
    };
    constraint.default_sequence.as_deref().map_or_else(
        || {
            cassie_sql::default_expression::parse_volatile_default_expression(expression)
                .is_some_and(|canonical| canonical == expression)
                || cassie_sql::definition_guard::null_safe_default(expression)
        },
        |sequence| {
            expression == cassie_sql::sequence_default::canonical_nextval_expression(sequence)
        },
    )
}

fn visit_changed<V>(
    before: &HashMap<String, V>,
    after: &HashMap<String, V>,
    include: impl Fn(&str, &V) -> bool,
    equal: impl Fn(&V, &V, &QueryExecutionControls) -> Result<bool, CassieError>,
    controls: &QueryExecutionControls,
    mut visit: impl FnMut(&str, &V) -> Result<bool, CassieError>,
) -> Result<bool, CassieError> {
    for (key, old) in before {
        controls.check_interruption()?;
        if !include(key, old) {
            continue;
        }
        if let Some(new) = after.get(key) {
            if equal(old, new, controls)? {
                continue;
            }
            if !visit(key, new)? {
                return Ok(false);
            }
        }
        if !visit(key, old)? {
            return Ok(false);
        }
    }
    for (key, new) in after {
        controls.check_interruption()?;
        if !before.contains_key(key) && include(key, new) && !visit(key, new)? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl CatalogReadGuards<'_> {
    fn collect_table_changes(
        &self,
        after: &Self,
        owner: &DatabaseMeta,
        controls: &QueryExecutionControls,
        scope: &mut PublicationScope,
    ) -> Result<bool, CassieError> {
        if !self.matches_untracked_dependencies(after, owner, controls)? {
            return Ok(false);
        }
        let database = owner.name.as_str();
        let relation = |name: &str| name_may_belong_to(name, database, false);
        macro_rules! collect {
            ($field:ident) => {
                collect!($field, |key, _| relation(key), |key, _| scope
                    .record_relation(key, true));
            };
            ($field:ident, $include:expr, $visit:expr) => {
                collect!($field, $include, $visit, ExactMetadataEq::exact_eq);
            };
            ($field:ident, $include:expr, $visit:expr, $equal:path) => {
                if !visit_changed(
                    &self.$field,
                    &after.$field,
                    $include,
                    $equal,
                    controls,
                    $visit,
                )? {
                    return Ok(false);
                }
            };
        }
        collect!(collections);
        collect!(cardinality);
        collect!(projections, |key, _| relation(key), |key, projection| {
            Ok(
                projection.kind == crate::catalog::ProjectionKind::Collection
                    && projection.materialized.is_none()
                    && scope.record_relation(key, true)?,
            )
        });
        collect!(schemas, |key, _| relation(key), |key, schema| {
            // Table row types can depend on another table's declaration.
            for field in &schema.fields {
                controls.check_interruption()?;
                let mut kind = &field.data_type;
                while let crate::types::DataType::Array(inner) = kind {
                    controls.check_interruption()?;
                    kind = inner;
                }
                if matches!(kind, crate::types::DataType::Composite(_)) {
                    return Ok(false);
                }
            }
            scope.record_relation(key, true)
        });
        collect!(
            namespaces,
            |key, _| name_may_belong_to(key, database, true),
            |key, _| {
                match SchemaId::parse_canonical(key) {
                    Some(schema) => scope.record(&schema, true),
                    None => Ok(false),
                }
            }
        );
        collect!(
            indexes,
            |_, value| relation(&value.collection),
            |_, index| {
                if !index.expressions.is_empty() || index.predicate.is_some() {
                    return Ok(false);
                }
                scope.record_relation(&index.collection, true)
            }
        );
        collect!(
            sequences,
            |key, _| relation(key),
            |key, sequence| {
                if let Some(owned) = &sequence.owned_by {
                    if !scope.record_relation(&owned.table, false)? {
                        return Ok(false);
                    }
                }
                scope.record_relation(key, true)
            },
            sequence_definition_exact_eq
        );
        collect!(constraints, |key, _| relation(key), |key, constraints| {
            Ok(scope.record_relation(key, true)? && scope.record_constraints(constraints)?)
        });
        collect!(
            object_comments,
            |_, value| value.address.database.eq_ignore_ascii_case(database),
            |_, comment| {
                // A comment on an object outside a table or schema, or on one
                // neither catalog names, keeps the database-wide conflict.
                match self.commented_schema(after, &comment.address) {
                    Some(schema) => scope.record(&schema, true),
                    None => Ok(false),
                }
            }
        );
        self.collect_stable_constraint_dependencies(after, database, controls, scope)
    }

    /// The schema of the table or schema a comment describes, found in the
    /// catalog before or after the change.
    fn commented_schema(
        &self,
        after: &Self,
        address: &crate::catalog::ObjectCommentAddress,
    ) -> Option<SchemaId> {
        const PG_CLASS_OID: u32 = 1259;
        const PG_NAMESPACE_OID: u32 = 2615;
        let oid = Some(address.object_oid);
        let normal_oid = cassie_core::catalog::object_identity::normal_oid;
        [self, after]
            .into_iter()
            .find_map(|catalog| match address.class_oid {
                PG_CLASS_OID => catalog
                    .collections
                    .iter()
                    .find(|(_, collection)| normal_oid(collection.storage_id) == oid)
                    .and_then(|(name, _)| RelationId::parse_canonical(name))
                    .map(|relation| relation.schema_id()),
                PG_NAMESPACE_OID => catalog
                    .namespaces
                    .iter()
                    .find(|(_, namespace)| normal_oid(namespace.object_id) == oid)
                    .and_then(|(name, _)| SchemaId::parse_canonical(name)),
                _ => None,
            })
    }

    fn matches_untracked_dependencies(
        &self,
        after: &Self,
        owner: &DatabaseMeta,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        let database = owner.name.as_str();
        if after.databases.get(database) != Some(owner)
            || !self.roles.exact_eq(&after.roles, controls)?
        {
            return Ok(false);
        }
        let relation = |name: &str| name_may_belong_to(name, database, false);
        macro_rules! unchanged {
            ($field:ident, $include:expr) => {
                if !matches_map(
                    &self.$field,
                    &after.$field,
                    $include,
                    ExactMetadataEq::exact_eq,
                    controls,
                )? {
                    return Ok(false);
                }
            };
        }
        // These maps can have incoming dependencies, including targets in
        // another schema, that cannot be represented by table ownership alone.
        unchanged!(views, |_, value| relation(&value.name));
        unchanged!(functions, |_, value| relation(&value.name));
        unchanged!(procedures, |_, value| relation(&value.name));
        unchanged!(composite_types, |_, value| relation(&value.name));
        unchanged!(domain_types, |_, value| relation(&value.name));
        unchanged!(enum_types, |_, value| relation(&value.name));
        unchanged!(property_graphs, |_, value| relation(&value.name));
        unchanged!(rollups, |_, value| relation(&value.name));
        unchanged!(retention_policies, |_, value| relation(&value.name));
        unchanged!(vector_indexes, |_, value| relation(&value.collection));
        unchanged!(extensions, |_, value| value.database == database);
        unchanged!(role_object_grants, |_, value| value.database_family
            == owner.physical_family);

        Ok(true)
    }

    fn collect_stable_constraint_dependencies(
        &self,
        after: &Self,
        database: &str,
        controls: &QueryExecutionControls,
        scope: &mut PublicationScope,
    ) -> Result<bool, CassieError> {
        for (name, constraints) in &*after.constraints {
            controls.check_interruption()?;
            if !name_may_belong_to(name, database, false) || !self.constraints.contains_key(name) {
                continue;
            }
            if let Some(relation) = RelationId::parse_canonical(name) {
                if scope
                    .changed
                    .contains(&relation.schema_id().canonical_name())
                    && !scope.record_constraints(constraints)?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
