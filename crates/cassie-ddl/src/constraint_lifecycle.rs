//! Constraint lifecycle policy over explicit SQL and catalog declarations.

use std::cell::OnceCell;
use std::collections::BTreeSet;

use cassie_core::catalog::declarations::UniqueNullPolicy;
use cassie_core::catalog::scope::local_name;
use cassie_sql::catalog_declarations::IndexMeta;
use cassie_sql::column_identifier::ColumnIdentifierPath;
use cassie_sql::composite_unique::{
    composite_primary_key_constraints, composite_unique_constraints,
};
use cassie_sql::declarations::{generated_constraint_name, FieldConstraint, NotNullOwnership};

/// One catalog relation supplied in canonical order. Iterating these sets on
/// demand lets the caller stop fetching constraints at the first dependency.
pub struct ConstraintRelation<A = ()> {
    /// Canonical collection name returned by the catalog.
    pub collection: String,
    /// Constraints currently registered for `collection`.
    pub constraints: Vec<FieldConstraint<A>>,
}

/// The foreign-key location and target field that make a DDL operation unsafe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyDependency {
    /// Collection that declares the foreign key.
    pub collection: String,
    /// Stored or generated name of the foreign key.
    pub constraint_name: String,
}

/// The data-only effects of dropping one named constraint.
#[derive(Debug)]
pub struct ConstraintDropPlan<A> {
    /// Constraint set after the named rule has been removed.
    pub remaining_constraints: Vec<FieldConstraint<A>>,
    /// Fields whose PRIMARY KEY or UNIQUE rule was removed.
    pub constrained_unique_fields: Vec<String>,
    /// The index backing the named constraint before the change.
    pub dropped_index: Option<String>,
}

/// Assigns PostgreSQL's table-level generated name to an unnamed composite key.
pub fn assign_composite_primary_key_name<A>(table: &str, additions: &mut [FieldConstraint<A>]) {
    let mut count = 0_usize;
    for constraint in additions.iter().filter(|field| field.primary_key) {
        if constraint.primary_key_name.is_some() {
            return;
        }
        count += 1;
    }
    if count > 1 {
        let name = format!("{}_pkey", cassie_core::catalog::scope::local_name(table));
        let mut members = additions.iter_mut().filter(|field| field.primary_key);
        if let Some(first) = members.next() {
            for member in members {
                member.primary_key_name = Some(name.clone());
            }
            first.primary_key_name = Some(name);
        }
    }
}

/// Validates and annotates a `UNIQUE USING INDEX` attachment from supplied metadata.
///
/// # Errors
/// Rejects missing, incompatible or already attached indexes.
pub fn validate_constraint_index_attachment<A>(
    table: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
    attached_index: Option<&IndexMeta>,
) -> Result<Option<String>, String> {
    let attached_index_name = additions
        .iter()
        .find_map(|constraint| constraint.constraint_index_name.clone());
    let Some(index_name) = attached_index_name.as_ref() else {
        return Ok(attached_index_name);
    };
    let attached_index = attached_index
        .ok_or_else(|| format!("index '{index_name}' disappeared before constraint attachment"))?;
    if existing.iter().any(|constraint| {
        (constraint.unique || constraint.primary_key)
            && constraint
                .unique_constraint_name(table)
                .eq_ignore_ascii_case(&attached_index.name)
    }) {
        return Err(format!(
            "index '{}' already backs a table constraint",
            attached_index.name
        ));
    }
    if !attached_index.can_back_unique_constraint() {
        return Err(format!(
            "index '{}' cannot back a UNIQUE constraint",
            attached_index.name
        ));
    }
    for constraint in additions {
        if constraint.unique {
            constraint.constraint_index_name = Some(index_name.clone());
        }
    }
    Ok(attached_index_name)
}

/// The name under which `table` has the constraint that dropping `requested`
/// removes. Names are compared exactly. Older versions stored an unquoted name
/// with its capitals, so a name that differs only in case is taken when it is
/// the only one.
#[must_use]
pub fn dropped_constraint_name<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    requested: &str,
) -> Option<String> {
    let mut spellings = constraint_spellings(table, constraints, requested);
    if let Some(name) = spellings.take(requested) {
        return Some(name);
    }
    let only = spellings.pop_first();
    only.filter(|_| spellings.is_empty())
}

/// The names of constraints that equal `requested` without regard to case.
fn constraint_spellings<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    requested: &str,
) -> BTreeSet<String> {
    let names = ConstraintNameMatcher::ignoring_case(table, requested);
    let mut spellings = BTreeSet::new();
    for constraint in constraints {
        let field = constraint.field.as_str();
        let declared = [
            (
                constraint.primary_key,
                ConstraintKind::PrimaryKey,
                &constraint.primary_key_name,
            ),
            (
                constraint.unique,
                ConstraintKind::Unique,
                &constraint.unique_name,
            ),
            (
                constraint.check.is_some(),
                ConstraintKind::Check,
                &constraint.check_name,
            ),
            (
                constraint.references_table.is_some(),
                ConstraintKind::ForeignKey,
                &constraint.foreign_key_name,
            ),
        ];
        for (present, kind, name) in declared {
            if present && names.matches(kind, field, name.as_deref()) {
                spellings.insert(name.clone().unwrap_or_else(|| {
                    generated_constraint_name(table, field, kind.generated_suffix())
                }));
            }
        }
    }
    spellings
}

/// Derives state cleanup for a named constraint without performing publication.
///
/// # Errors
/// Reports an absent constraint when the statement requires it to exist.
pub fn plan_constraint_drop<A>(
    table: &str,
    mut constraints: Vec<FieldConstraint<A>>,
    name: &str,
    if_exists: bool,
) -> Result<Option<ConstraintDropPlan<A>>, String> {
    let missing = || {
        if if_exists {
            return Ok(None);
        }
        Err(format!(
            "constraint '{name}' does not exist on collection '{table}'"
        ))
    };
    let spellings = constraint_spellings(table, &constraints, name);
    let names = if spellings.contains(name) {
        ConstraintNameMatcher::exact(table, name)
    } else if spellings.len() > 1 {
        return missing();
    } else {
        ConstraintNameMatcher::ignoring_case(table, name)
    };
    let dropped_index = constraint_index_to_drop(&constraints, &names);
    let mut constrained_unique_fields = Vec::new();
    let mut found = false;
    for constraint in &mut constraints {
        if names.matches(
            ConstraintKind::PrimaryKey,
            &constraint.field,
            constraint.primary_key_name.as_deref(),
        ) {
            constrained_unique_fields.push(constraint.field.clone());
            constraint.primary_key = false;
            constraint.primary_key_name = None;
            constraint.primary_key_oid = None;
            constraint.primary_key_ordinal = None;
            constraint.not_null_ownership = constraint
                .not_null_ownership
                .without_primary_key()
                .with_explicit();
            constraint.not_null = true;
            found = true;
        }
        if names.matches(
            ConstraintKind::Unique,
            &constraint.field,
            constraint.unique_name.as_deref(),
        ) {
            constrained_unique_fields.push(constraint.field.clone());
            constraint.unique = false;
            constraint.unique_null_policy = UniqueNullPolicy::Distinct;
            constraint.unique_name = None;
            constraint.unique_oid = None;
            constraint.unique_ordinal = None;
            found = true;
        }
        if names.matches(
            ConstraintKind::Check,
            &constraint.field,
            constraint.check_name.as_deref(),
        ) {
            constraint.check = None;
            constraint.check_name = None;
            constraint.check_oid = None;
            found = true;
        }
        if names.matches(
            ConstraintKind::ForeignKey,
            &constraint.field,
            constraint.foreign_key_name.as_deref(),
        ) {
            constraint.clear_foreign_key();
            found = true;
        }
    }
    if !found {
        return missing();
    }

    Ok(Some(ConstraintDropPlan {
        remaining_constraints: constraints,
        constrained_unique_fields,
        dropped_index,
    }))
}

/// Composite constraint names that include `field`, in primary-key then unique order.
#[must_use]
pub fn composite_constraints_on_field<A>(
    field: &str,
    constraints: &[FieldConstraint<A>],
) -> Vec<String> {
    composite_primary_key_constraints(constraints)
        .into_iter()
        .chain(composite_unique_constraints(constraints))
        .filter(|composite| {
            composite
                .fields
                .iter()
                .any(|member| ColumnIdentifierPath::same_stored_field(member, field))
        })
        .map(|composite| composite.name)
        .collect()
}

/// Removes every rule of the dropped column `field`: each record of it and each
/// multi-column key that has it. As in `PostgreSQL`, the other columns of such a
/// primary key stay NOT NULL. Returns whether anything changed.
pub fn drop_column_constraints<A>(field: &str, constraints: &mut Vec<FieldConstraint<A>>) -> bool {
    let keys = composite_constraints_on_field(field, constraints);
    let mut include_keys = Vec::new();
    for constraint in constraints.iter().filter(|constraint| {
        constraint
            .constraint_index_include_fields
            .iter()
            .any(|included| ColumnIdentifierPath::same_stored_field(included, field))
    }) {
        if let Some(name) = constraint.primary_key_name.as_ref() {
            include_keys.push(name.clone());
        }
        if let Some(name) = constraint.unique_name.as_ref() {
            include_keys.push(name.clone());
        }
    }
    let of_dropped_key = |name: Option<&str>| {
        name.is_some_and(|name| keys.iter().any(|key| key.eq_ignore_ascii_case(name)))
    };
    let before = constraints.len();
    constraints
        .retain(|constraint| !ColumnIdentifierPath::same_stored_field(&constraint.field, field));
    let mut changed = constraints.len() != before;
    for constraint in constraints.iter_mut() {
        if constraint.primary_key && of_dropped_key(constraint.primary_key_name.as_deref()) {
            constraint.primary_key = false;
            constraint.primary_key_name = None;
            constraint.primary_key_oid = None;
            constraint.primary_key_ordinal = None;
            if constraint.not_null {
                constraint.not_null_ownership = NotNullOwnership::Explicit;
            }
            changed = true;
        }
        if constraint.unique && of_dropped_key(constraint.unique_name.as_deref()) {
            constraint.unique = false;
            constraint.unique_null_policy = UniqueNullPolicy::Distinct;
            constraint.unique_name = None;
            constraint.unique_oid = None;
            constraint.unique_ordinal = None;
            changed = true;
        }
        if constraint.primary_key
            && constraint.primary_key_name.as_ref().is_some_and(|name| {
                include_keys
                    .iter()
                    .any(|included| included.eq_ignore_ascii_case(name))
            })
        {
            constraint.primary_key = false;
            constraint.primary_key_name = None;
            constraint.primary_key_oid = None;
            constraint.primary_key_ordinal = None;
            changed = true;
        }
        if constraint.unique
            && constraint.unique_name.as_ref().is_some_and(|name| {
                include_keys
                    .iter()
                    .any(|included| included.eq_ignore_ascii_case(name))
            })
        {
            constraint.unique = false;
            constraint.unique_null_policy = UniqueNullPolicy::Distinct;
            constraint.unique_name = None;
            constraint.unique_oid = None;
            constraint.unique_ordinal = None;
            changed = true;
        }
    }
    if changed {
        constraints.retain(constraint_is_populated);
    }
    changed
}

/// Returns an error when `index` is required by a table key constraint.
#[must_use]
pub fn constraint_index_drop_error<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    index: &str,
) -> Option<String> {
    let required_by_primary_key = constraints.iter().any(|constraint| {
        constraint.primary_key
            && primary_key_index_name(table, constraint).eq_ignore_ascii_case(index)
    });
    let required_by_unique_constraint = constraints.iter().any(|constraint| {
        constraint.unique
            && !constraint.primary_key
            && constraint
                .unique_constraint_name(table)
                .eq_ignore_ascii_case(index)
    });
    if required_by_primary_key || required_by_unique_constraint {
        Some(format!(
            "cannot drop index '{index}' because constraint '{index}' on '{table}' requires it; drop the constraint instead"
        ))
    } else {
        None
    }
}

/// Finds an inbound foreign key that depends on a key constraint being dropped.
#[must_use]
pub fn referenced_constraint_dependency<A>(
    table: &str,
    fields: &[String],
    relations: impl IntoIterator<Item = ConstraintRelation<A>>,
) -> Option<ForeignKeyDependency> {
    relations.into_iter().find_map(|relation| {
        relation.constraints.iter().find_map(|constraint| {
            if references_table(constraint, table)
                && fields
                    .iter()
                    .any(|field| references_field(constraint, field))
            {
                Some(foreign_key_dependency(&relation.collection, constraint))
            } else {
                None
            }
        })
    })
}

/// Finds an inbound foreign key that blocks dropping `table` without CASCADE.
#[must_use]
pub fn referenced_table_dependency<A>(
    table: &str,
    relations: impl IntoIterator<Item = ConstraintRelation<A>>,
) -> Option<ForeignKeyDependency> {
    relations.into_iter().find_map(|relation| {
        if relation.collection.eq_ignore_ascii_case(table) {
            return None;
        }
        relation
            .constraints
            .iter()
            .find(|constraint| references_table(constraint, table))
            .map(|constraint| foreign_key_dependency(&relation.collection, constraint))
    })
}

/// Finds an inbound foreign key that blocks dropping `table.field` without CASCADE.
#[must_use]
pub fn referenced_column_dependency<A>(
    table: &str,
    field: &str,
    relations: impl IntoIterator<Item = ConstraintRelation<A>>,
) -> Option<ForeignKeyDependency> {
    relations.into_iter().find_map(|relation| {
        relation.constraints.iter().find_map(|constraint| {
            let declared_on_dropped_column = relation.collection.eq_ignore_ascii_case(table)
                && ColumnIdentifierPath::same_stored_field(&constraint.field, field);
            if references_table(constraint, table)
                && references_field(constraint, field)
                && !declared_on_dropped_column
            {
                Some(foreign_key_dependency(&relation.collection, constraint))
            } else {
                None
            }
        })
    })
}

/// Finds an inbound foreign key that depends solely on the supplied unique index.
/// Only a single-column index can back a foreign key in this path.
#[must_use]
pub fn referenced_unique_index_dependency<A>(
    table: &str,
    fields: &[String],
    has_alternative_unique_key: bool,
    relations: impl IntoIterator<Item = ConstraintRelation<A>>,
) -> Option<ForeignKeyDependency> {
    if fields.len() != 1 || has_alternative_unique_key {
        return None;
    }
    referenced_constraint_dependency(table, fields, relations)
}

/// Foreign keys to remove for a CASCADE drop of a relation or referenced field.
#[must_use]
pub fn foreign_keys_to_drop_for_target<A>(
    table: &str,
    field: Option<&str>,
    relations: impl IntoIterator<Item = ConstraintRelation<A>>,
) -> Vec<(String, String)> {
    let mut dependents = Vec::new();
    for relation in relations {
        for constraint in &relation.constraints {
            if references_table(constraint, table)
                && field.is_none_or(|field| references_field(constraint, field))
                && !(relation.collection.eq_ignore_ascii_case(table)
                    && field.is_some_and(|field| {
                        ColumnIdentifierPath::same_stored_field(&constraint.field, field)
                    }))
            {
                dependents.push((
                    relation.collection.clone(),
                    constraint.foreign_key_constraint_name(&relation.collection),
                ));
            }
        }
    }
    dependents
}

/// Removes a foreign key declared on `field` while preserving other column metadata.
pub fn clear_foreign_keys_on_column<A>(
    field: &str,
    constraints: &mut Vec<FieldConstraint<A>>,
) -> bool {
    let mut changed = false;
    for constraint in constraints.iter_mut() {
        if ColumnIdentifierPath::same_stored_field(&constraint.field, field)
            && constraint.references_table.is_some()
        {
            constraint.clear_foreign_key();
            changed = true;
        }
    }
    if changed {
        constraints.retain(constraint_is_populated);
    }
    changed
}

/// Removes the CHECKs declared on `field`, returning whether there was one.
pub fn clear_checks_on_column<A>(field: &str, constraints: &mut Vec<FieldConstraint<A>>) -> bool {
    let mut changed = false;
    for constraint in constraints.iter_mut() {
        if ColumnIdentifierPath::same_stored_field(&constraint.field, field)
            && constraint.check.is_some()
        {
            constraint.check = None;
            constraint.check_name = None;
            changed = true;
        }
    }
    if changed {
        constraints.retain(constraint_is_populated);
    }
    changed
}

/// Rewrites references to `table.from` within one relation's constraint set.
pub fn rewrite_referenced_field<A>(
    constraints: &mut [FieldConstraint<A>],
    table: &str,
    from: &str,
    to: &str,
) -> bool {
    let mut changed = false;
    for constraint in constraints {
        if references_table(constraint, table) && references_field(constraint, from) {
            constraint.references_field = Some(to.to_string());
            changed = true;
        }
    }
    changed
}

/// Rewrites references to `table` within one relation's constraint set.
pub fn rewrite_referenced_table<A>(
    constraints: &mut [FieldConstraint<A>],
    table: &str,
    next_table: &str,
) -> bool {
    let mut changed = false;
    for constraint in constraints {
        if references_table(constraint, table) {
            constraint.references_table = Some(next_table.to_string());
            changed = true;
        }
    }
    changed
}

fn foreign_key_dependency<A>(
    collection: &str,
    constraint: &FieldConstraint<A>,
) -> ForeignKeyDependency {
    ForeignKeyDependency {
        collection: collection.to_string(),
        constraint_name: constraint.foreign_key_constraint_name(collection),
    }
}

fn references_table<A>(constraint: &FieldConstraint<A>, table: &str) -> bool {
    constraint
        .references_table
        .as_deref()
        .is_some_and(|target| target.eq_ignore_ascii_case(table))
}

fn references_field<A>(constraint: &FieldConstraint<A>, field: &str) -> bool {
    constraint
        .references_field
        .as_deref()
        .is_some_and(|target| ColumnIdentifierPath::same_stored_field(target, field))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstraintKind {
    PrimaryKey,
    Unique,
    Check,
    ForeignKey,
}

impl ConstraintKind {
    /// What a generated name of this kind ends in.
    const fn generated_suffix(self) -> &'static str {
        match self {
            Self::PrimaryKey => "pkey",
            Self::Unique => "key",
            Self::Check => "check",
            Self::ForeignKey => "fkey",
        }
    }
}

struct ConstraintNameMatcher<'a> {
    table: &'a str,
    requested: &'a str,
    /// Whether two parts of a name are the same.
    same: fn(&[u8], &[u8]) -> bool,
    generated: Option<(ConstraintKind, &'a [u8])>,
    generated_field: OnceCell<Option<&'a [u8]>>,
}

impl<'a> ConstraintNameMatcher<'a> {
    fn exact(table: &'a str, requested: &'a str) -> Self {
        Self::new(table, requested, |left, right| left == right)
    }

    fn ignoring_case(table: &'a str, requested: &'a str) -> Self {
        Self::new(table, requested, <[u8]>::eq_ignore_ascii_case)
    }

    fn new(table: &'a str, requested: &'a str, same: fn(&[u8], &[u8]) -> bool) -> Self {
        // generated_constraint_name spells this as "<local table>_<field>_<kind>".
        // Only the kind can be separated by suffix because the other parts can contain underscores.
        let kinds = [
            ConstraintKind::PrimaryKey,
            ConstraintKind::Unique,
            ConstraintKind::Check,
            ConstraintKind::ForeignKey,
        ];
        let generated = kinds.into_iter().find_map(|kind| {
            let suffix = kind.generated_suffix().as_bytes();
            let prefix_len = requested.len().checked_sub(suffix.len())?;
            let (prefix, tail) = requested.as_bytes().split_at(prefix_len);
            let prefix = prefix.strip_suffix(b"_")?;
            same(tail, suffix).then_some((kind, prefix))
        });
        Self {
            table,
            requested,
            same,
            generated,
            generated_field: OnceCell::new(),
        }
    }

    /// Whether a constraint that is stored as `name` is the requested one.
    fn is(&self, name: &str) -> bool {
        (self.same)(name.as_bytes(), self.requested.as_bytes())
    }

    fn matches(&self, kind: ConstraintKind, field: &str, explicit_name: Option<&str>) -> bool {
        if let Some(name) = explicit_name {
            return self.is(name);
        }
        let Some((requested_kind, prefix)) = self.generated else {
            return false;
        };
        if kind != requested_kind {
            return false;
        }
        if kind == ConstraintKind::PrimaryKey {
            return (self.same)(prefix, local_name(self.table).as_bytes());
        }
        // Resolve the table only when a generated name could match, and cache misses too.
        self.generated_field
            .get_or_init(|| {
                let relation = local_name(self.table);
                let (name, field) = prefix.split_at_checked(relation.len())?;
                if (self.same)(name, relation.as_bytes()) {
                    field.strip_prefix(b"_")
                } else {
                    None
                }
            })
            .is_some_and(|requested_field| (self.same)(requested_field, field.as_bytes()))
    }
}

fn constraint_is_populated<A>(constraint: &FieldConstraint<A>) -> bool {
    constraint.primary_key
        || constraint.unique
        || constraint.not_null
        || constraint.default_value.is_some()
        || constraint.default_expression.is_some()
        || constraint.default_sequence.is_some()
        || constraint.check.is_some()
        || constraint.references_table.is_some()
        || constraint.storage.is_some()
        || constraint.compression.is_some()
}

/// Select reservations to release once inbound foreign keys and graph keys pass.
#[must_use]
pub fn unique_fields_without_constraints<A>(
    constraints: &[FieldConstraint<A>],
    candidates: Vec<String>,
) -> Vec<String> {
    candidates
        .into_iter()
        .filter(|field| {
            !constraints.iter().any(|constraint| {
                ColumnIdentifierPath::same_stored_field(&constraint.field, field)
                    && (constraint.unique || constraint.primary_key)
            })
        })
        .collect()
}

/// After the inbound foreign-key check, remove empty declarations and return
/// the indexes the caller must check against property graph keys.
#[must_use]
pub fn prune_constraint_metadata<A>(
    table: &str,
    remaining: &mut Vec<FieldConstraint<A>>,
    dropped_index: Option<String>,
) -> Vec<String> {
    remaining.retain(constraint_is_populated);
    let mut indexes = dropped_index.into_iter().collect::<Vec<_>>();
    if !remaining.iter().any(|constraint| constraint.primary_key) {
        indexes.push(format!(
            "{}_pkey",
            cassie_core::catalog::scope::local_name(table)
        ));
    }
    indexes
}

fn constraint_index_to_drop<A>(
    constraints: &[FieldConstraint<A>],
    names: &ConstraintNameMatcher<'_>,
) -> Option<String> {
    let composite_primary_key = composite_primary_key_constraints(constraints)
        .into_iter()
        .find(|constraint| names.is(&constraint.name))
        .map(|constraint| constraint.name);
    let primary_key = constraints
        .iter()
        .find(|constraint| {
            constraint.primary_key
                && names.matches(
                    ConstraintKind::PrimaryKey,
                    &constraint.field,
                    constraint.primary_key_name.as_deref(),
                )
        })
        .map(|constraint| primary_key_index_name(names.table, constraint));
    let composite_unique = composite_unique_constraints(constraints)
        .into_iter()
        .find(|constraint| names.is(&constraint.name))
        .map(|constraint| constraint.name);
    composite_primary_key
        .or(primary_key)
        .or(composite_unique)
        .or_else(|| {
            constraints
                .iter()
                .find(|constraint| {
                    constraint.unique
                        && !constraint.primary_key
                        && names.matches(
                            ConstraintKind::Unique,
                            &constraint.field,
                            constraint.unique_name.as_deref(),
                        )
                })
                .map(|constraint| constraint.unique_constraint_name(names.table))
        })
}

fn primary_key_index_name<A>(table: &str, constraint: &FieldConstraint<A>) -> String {
    constraint
        .primary_key_name
        .clone()
        .unwrap_or_else(|| format!("{}_pkey", cassie_core::catalog::scope::local_name(table)))
}

#[cfg(test)]
mod tests;
