//! Conflict scopes for ordinary transactional table and schema publication.

use std::collections::{BTreeSet, HashMap};

use cassie_core::catalog::object_comment::ObjectCommentAddress;
use cassie_core::catalog::projection::ProjectionKind;
use cassie_core::catalog::scope::{DatabaseMeta, RelationId, SchemaId};
use cassie_core::request::accounted::json::JSON_MAP_ENTRY_BYTES;
use cassie_core::types::DataType;
use cassie_sql::catalog_declarations::IndexKind;
use cassie_sql::declarations::FieldConstraint;

use super::CatalogReadGuards;
use crate::snapshot::{
    matches_map, name_may_belong_to, sequence_definition_exact_eq, ExactMetadataEq,
    SnapshotControls, SnapshotReservation,
};
use crate::state::CatalogState;
use crate::CollectionSchema;

/// Reports whether a table or schema publication can be rebased over the live catalog.
///
/// The scoped base and both candidate catalogs are stable while the caller
/// owns the publication gates. Cases with untracked dependencies keep the
/// original database-wide conflict boundary.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn can_rebase_table_publication<A, C>(
    live_state: &CatalogState<A>,
    base_state: &CatalogState<A>,
    staged_state: &CatalogState<A>,
    owner: &DatabaseMeta,
    row_collections: &[String],
    controls: &C,
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let (live, base, staged) = publication_guards(live_state, base_state, staged_state, controls)?;
    let mut pending = PublicationScope::<C>::new(controls)?;
    let mut published = PublicationScope::<C>::new(controls)?;
    if !base.collect_table_changes(&staged, owner, controls, &mut pending, Side::Staged)?
        || !base.collect_table_changes(&live, owner, controls, &mut published, Side::Live)?
        || pending.changed.is_empty()
    {
        return Ok(false);
    }
    for collection in row_collections {
        controls.check_interruption()?;
        if !pending.record_relation(collection, false)? {
            return Ok(false);
        }
        // Index cleanup gates also name newly staged collections. An
        // existing row target must retain its exact definition, checked
        // by the two catalog comparisons above.
        pending.only_additions &= staged
            .collections
            .get(collection)
            .is_some_and(|target| target.name == *collection);
    }
    let independent_schemas = pending.changed.is_disjoint(&published.dependencies)
        && published.changed.is_disjoint(&pending.dependencies);
    if !independent_schemas {
        if !pending.only_additions || !published.only_additions {
            return Ok(false);
        }
        for schema in pending.changed.union(&published.changed) {
            controls.check_interruption()?;
            if !base.namespaces.contains_key(schema) {
                return Ok(false);
            }
        }
        if !base.disjoint_additions(&staged, &live, &owner.name, controls)? {
            return Ok(false);
        }
    }
    staged.new_index_identities_are_free(&base, &live, &owner.name, controls)
}

type PublicationGuards<'a, A> = (
    CatalogReadGuards<'a, A>,
    CatalogReadGuards<'a, A>,
    CatalogReadGuards<'a, A>,
);

/// Read guards of the live, base and staged catalogs, held together.
pub(super) fn publication_guards<'a, A, C>(
    live_state: &'a CatalogState<A>,
    base_state: &'a CatalogState<A>,
    staged_state: &'a CatalogState<A>,
    controls: &C,
) -> Result<PublicationGuards<'a, A>, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    loop {
        controls.check_interruption()?;
        if let (Some(live), Some(base), Some(staged)) = (
            CatalogReadGuards::try_from(live_state),
            CatalogReadGuards::try_from(base_state),
            CatalogReadGuards::try_from(staged_state),
        ) {
            return Ok((live, base, staged));
        }
        std::thread::yield_now();
    }
}

impl<A: Clone> CatalogReadGuards<'_, A> {
    /// Only build a combined namespace when both deltas are pure additions
    /// apart from live maintenance. The live delta may span several commits.
    fn disjoint_additions<C>(
        &self,
        staged: &Self,
        live: &Self,
        database: &str,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let mut names = RelationNames::<C> {
            claimed: BTreeSet::new(),
            memory: controls.reserve(0)?,
        };
        for catalog in [staged, live] {
            let mut added_table = false;
            for table in catalog.collections.keys() {
                controls.check_interruption()?;
                if self.collections.contains_key(table)
                    || !name_may_belong_to(table, database, false)
                {
                    continue;
                }
                if !names.claim(database, table, None, controls)? {
                    return Ok(false);
                }
                added_table = true;
            }
            if !added_table {
                return Ok(false);
            }
            for (key, index) in &*catalog.indexes {
                controls.check_interruption()?;
                if !self.indexes.contains_key(key)
                    && name_may_belong_to(&index.collection, database, false)
                    && !names.claim(database, &index.collection, Some(&index.name), controls)?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Whether every index this transaction added keeps its OID over `live`.
    /// Each block chose its index OIDs against its own base; a rebase must
    /// not publish two indexes under one OID, so such a block retries. An OID
    /// that an index of the base already had was kept on purpose: the refresh
    /// of a materialized view copies its indexes to the new output.
    pub(super) fn new_index_identities_are_free<C>(
        &self,
        base: &Self,
        live: &Self,
        database: &str,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        for (key, index) in &*self.indexes {
            controls.check_interruption()?;
            // The READ COMMITTED base is database-scoped. The staged overlay
            // can also contain unchanged indexes from other databases.
            if base.indexes.contains_key(key)
                || !name_may_belong_to(&index.collection, database, false)
            {
                continue;
            }
            // The raw collection:name key can collide even when the
            // schema-qualified SQL names differ (quoted colons).
            if live.indexes.contains_key(key) {
                return Ok(false);
            }
            let Some(oid) = index.catalog_oid() else {
                continue;
            };
            for (key, published) in &*live.indexes {
                controls.check_interruption()?;
                let kept = base
                    .indexes
                    .get(key)
                    .is_some_and(|index| index.catalog_oid() == Some(oid));
                if published.catalog_oid() == Some(oid) && !kept {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

struct RelationNames<C: SnapshotControls> {
    claimed: BTreeSet<(String, String)>,
    memory: C::Reservation,
}

impl<C: SnapshotControls> RelationNames<C> {
    /// As in `index_relation_name_occupied`, the table determines the schema.
    /// Primary keys often carry a local name, secondary indexes a qualified
    /// name. Keep quoted components separate and reject ASCII case ambiguity.
    fn claim(
        &mut self,
        database: &str,
        table: &str,
        index: Option<&str>,
        controls: &C,
    ) -> Result<bool, C::Error> {
        let Some(owner) = controls.parse_name_parts(table)? else {
            return Ok(false);
        };
        let [db, schema, local] = owner.values.as_slice() else {
            return Ok(false);
        };
        if db != database {
            return Ok(false);
        }
        let parsed;
        let name = if let Some(raw) = index {
            let Some(parts) = controls.parse_name_parts(raw)? else {
                return Ok(false);
            };
            parsed = parts;
            match parsed.values.as_slice() {
                [name] => name,
                [database, namespace, name] if database == db && namespace == schema => name,
                _ => return Ok(false),
            }
        } else {
            local
        };
        self.memory.try_grow(
            JSON_MAP_ENTRY_BYTES
                .saturating_add(schema.len())
                .saturating_add(name.len()),
        )?;
        Ok(self
            .claimed
            .insert((schema.to_ascii_lowercase(), name.to_ascii_lowercase())))
    }
}

#[cfg(test)]
#[path = "rebase_tests.rs"]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Staged,
    Live,
}

struct PublicationScope<C: SnapshotControls> {
    // A stricter proof applies only when the existing schema checks overlap.
    only_additions: bool,
    changed: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    memory: C::Reservation,
}

impl<C: SnapshotControls> PublicationScope<C> {
    fn new(controls: &C) -> Result<Self, C::Error> {
        Ok(Self {
            only_additions: true,
            changed: BTreeSet::new(),
            dependencies: BTreeSet::new(),
            memory: controls.reserve(0)?,
        })
    }

    fn record(&mut self, schema: &SchemaId, changed: bool) -> Result<bool, C::Error> {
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
        memory: &mut C::Reservation,
    ) -> Result<(), C::Error> {
        if !set.contains(schema) {
            memory.try_grow(JSON_MAP_ENTRY_BYTES.saturating_add(schema.len()))?;
            set.insert(schema.to_owned());
        }
        Ok(())
    }

    fn record_relation(&mut self, name: &str, changed: bool) -> Result<bool, C::Error> {
        match RelationId::parse_canonical(name) {
            Some(relation) => self.record(&relation.schema_id(), changed),
            // Embedded catalog keys without a canonical scope cannot be
            // classified as independent SQL changes.
            None => Ok(false),
        }
    }

    fn record_constraints<A>(
        &mut self,
        constraints: &[FieldConstraint<A>],
        stable_base: Option<&CatalogReadGuards<'_, A>>,
    ) -> Result<bool, C::Error> {
        for constraint in constraints {
            // A table CHECK admits no subquery or function call, so beyond
            // its own row it can name only types, which every rebase compares
            // database-wide. Defaults are classified by form.
            if !default_names_no_objects(constraint) {
                return Ok(false);
            }
            // Keep recording the dependency on either pass. Only an existing
            // target can be independent of fresh additions. The collection
            // and sequence comparisons reject changes to its definition.
            if let Some(table) = &constraint.references_table {
                self.only_additions &=
                    stable_base.is_some_and(|base| base.collections.contains_key(table));
                if !self.record_relation(table, false)? {
                    return Ok(false);
                }
            }
            if let Some(sequence) = &constraint.default_sequence {
                self.only_additions &=
                    stable_base.is_some_and(|base| base.sequences.contains_key(sequence));
                if !self.record_relation(sequence, false)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Whether a column default reads nothing but its own sequence, which the
/// caller records: the parser stores only these closed forms.
fn default_names_no_objects<A>(constraint: &FieldConstraint<A>) -> bool {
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

pub(super) fn independent_row_type<C: SnapshotControls>(
    schema: &CollectionSchema,
    controls: &C,
) -> Result<bool, C::Error> {
    // Table row types can depend on another table's declaration.
    for field in &schema.fields {
        controls.check_interruption()?;
        let mut kind = &field.data_type;
        while let DataType::Array(inner) = kind {
            controls.check_interruption()?;
            kind = inner;
        }
        if matches!(kind, DataType::Composite(_)) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn visit_changed<V, C: SnapshotControls>(
    before: &HashMap<String, V>,
    after: &HashMap<String, V>,
    include: impl Fn(&str, &V) -> bool,
    equal: impl Fn(&V, &V, &C) -> Result<bool, C::Error>,
    controls: &C,
    mut visit: impl FnMut(&str, &V) -> Result<bool, C::Error>,
) -> Result<bool, C::Error> {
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

impl<A: Clone> CatalogReadGuards<'_, A> {
    fn collect_table_changes<C>(
        &self,
        after: &Self,
        owner: &DatabaseMeta,
        controls: &C,
        scope: &mut PublicationScope<C>,
        side: Side,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        if !self.matches_untracked_dependencies(after, owner, controls)? {
            return Ok(false);
        }
        let database = owner.name.as_str();
        let relation = |name: &str| name_may_belong_to(name, database, false);
        let fresh =
            |key: &str| !self.collections.contains_key(key) && after.collections.contains_key(key);
        macro_rules! collect {
            ($field:ident, $include:expr, $visit:expr) => {
                if !visit_changed(
                    &self.$field,
                    &after.$field,
                    $include,
                    ExactMetadataEq::exact_eq,
                    controls,
                    $visit,
                )? {
                    return Ok(false);
                }
            };
        }
        collect!(collections, |key, _| relation(key), |key, table| {
            scope.only_additions &= fresh(key) && table.name == key;
            scope.record_relation(key, true)
        });
        collect!(cardinality, |key, _| relation(key), |key, _| {
            scope.only_additions &= (fresh(key) && !self.cardinality.contains_key(key))
                || (side == Side::Live && self.collections.contains_key(key));
            scope.record_relation(key, true)
        });
        collect!(projections, |key, _| relation(key), |key, projection| {
            scope.only_additions &= projection.collection == key
                && ((fresh(key) && !self.projections.contains_key(key))
                    || (side == Side::Live
                        && self.projection_maintenance(after, key, controls)?));
            Ok(projection.kind == ProjectionKind::Collection
                && projection.materialized.is_none()
                && scope.record_relation(key, true)?)
        });
        collect!(schemas, |key, _| relation(key), |key, schema| {
            scope.only_additions &=
                fresh(key) && !self.schemas.contains_key(key) && schema.collection == key;
            Ok(independent_row_type(schema, controls)? && scope.record_relation(key, true)?)
        });
        collect!(
            namespaces,
            |key, _| name_may_belong_to(key, database, true),
            |key, _| {
                scope.only_additions = false;
                match SchemaId::parse_canonical(key) {
                    Some(schema) => scope.record(&schema, true),
                    None => Ok(false),
                }
            }
        );
        collect!(
            indexes,
            |_, value| relation(&value.collection),
            |key, index| {
                scope.only_additions &= fresh(&index.collection)
                    && !self.indexes.contains_key(key)
                    && index.kind == IndexKind::Scalar;
                if !index.expressions.is_empty() || index.predicate.is_some() {
                    return Ok(false);
                }
                scope.record_relation(&index.collection, true)
            }
        );
        collect!(constraints, |key, _| relation(key), |key, constraints| {
            scope.only_additions &= fresh(key) && !self.constraints.contains_key(key);
            Ok(scope.record_relation(key, true)? && scope.record_constraints(constraints, None)?)
        });
        collect!(
            object_comments,
            |_, value| value.address.database.eq_ignore_ascii_case(database),
            |_, comment| {
                scope.only_additions = false;
                // A comment on an object outside a table or schema, or on one
                // neither catalog names, keeps the database-wide conflict.
                match self.commented_schema(after, &comment.address) {
                    Some(schema) => scope.record(&schema, true),
                    None => Ok(false),
                }
            }
        );
        Ok(
            self.collect_sequence_changes(after, database, controls, scope)?
                && self.collect_stable_constraint_dependencies(after, database, controls, scope)?,
        )
    }

    fn collect_sequence_changes<C>(
        &self,
        after: &Self,
        database: &str,
        controls: &C,
        scope: &mut PublicationScope<C>,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        visit_changed(
            &self.sequences,
            &after.sequences,
            |key, _| name_may_belong_to(key, database, false),
            sequence_definition_exact_eq,
            controls,
            |key, sequence| {
                scope.only_additions = false;
                if let Some(owned) = &sequence.owned_by {
                    if !scope.record_relation(&owned.table, false)? {
                        return Ok(false);
                    }
                }
                scope.record_relation(key, true)
            },
        )
    }

    /// Match the `refresh_collection_projection_metadata` maintenance boundary.
    /// Both records pass the ordinary collection checks in `visit_changed`.
    pub(super) fn projection_maintenance<C>(
        &self,
        live: &Self,
        key: &str,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let (Some(before), Some(after)) = (self.projections.get(key), live.projections.get(key))
        else {
            return Ok(false);
        };
        Ok(self.collections.contains_key(key)
            && before.schema_version == after.schema_version
            && before
                .projection_id
                .exact_eq(&after.projection_id, controls)?)
    }

    /// The schema of the table or schema a comment describes, found in the
    /// catalog before or after the change.
    fn commented_schema(&self, after: &Self, address: &ObjectCommentAddress) -> Option<SchemaId> {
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

    pub(super) fn matches_untracked_dependencies<C>(
        &self,
        after: &Self,
        owner: &DatabaseMeta,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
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

    fn collect_stable_constraint_dependencies<C>(
        &self,
        after: &Self,
        database: &str,
        controls: &C,
        scope: &mut PublicationScope<C>,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        for (name, constraints) in &*after.constraints {
            controls.check_interruption()?;
            if !name_may_belong_to(name, database, false) || !self.constraints.contains_key(name) {
                continue;
            }
            if let Some(relation) = RelationId::parse_canonical(name) {
                if scope
                    .changed
                    .contains(&relation.schema_id().canonical_name())
                    && !scope.record_constraints(constraints, Some(self))?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
