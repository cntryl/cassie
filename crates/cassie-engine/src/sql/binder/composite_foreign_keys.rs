//! Binds foreign keys over several columns.

use std::collections::BTreeMap;

use super::{resolve_relation_name, Catalog, CollectionSchema};
use crate::catalog::{local_name, FieldConstraint};
use crate::sql::binder::assignment_casts::{foreign_key_comparable, incomparable_foreign_key};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_binder::BindingContext;
use cassie_runtime::{CassieError, DiagnosticError};

type Columns = Vec<(String, DataType)>;

/// The table that declares the key, as the statement leaves it.
pub(super) struct Owner<'a> {
    pub(super) table: &'a str,
    pub(super) columns: &'a [(String, DataType)],
    /// The PRIMARY KEY and UNIQUE constraints of a table that is being created,
    /// which the catalog does not hold yet.
    pub(super) new_keys: Option<&'a OwnKeys>,
}

/// The columns of the keys that a new table declares.
#[derive(Default)]
pub(super) struct OwnKeys {
    primary: Vec<String>,
    unique: Vec<Vec<String>>,
}

impl OwnKeys {
    pub(super) fn of(constraints: &[FieldConstraint]) -> Self {
        let primary = key_columns(
            constraints
                .iter()
                .filter(|constraint| constraint.primary_key),
            |constraint| constraint.primary_key_ordinal,
        );
        let mut named = BTreeMap::<_, Vec<&FieldConstraint>>::new();
        for constraint in constraints.iter().filter(|constraint| constraint.unique) {
            let single = constraint
                .unique_name
                .is_none()
                .then_some(&constraint.field);
            let key = (constraint.unique_name.as_ref(), single);
            named.entry(key).or_default().push(constraint);
        }
        let mut unique = named
            .into_values()
            .map(|members| key_columns(members.into_iter(), |member| member.unique_ordinal))
            .collect::<Vec<_>>();
        unique.push(primary.clone());
        Self { primary, unique }
    }
}

/// The columns of the PRIMARY KEY among `constraints`, in the order of the key.
fn primary_key(constraints: &[FieldConstraint]) -> Vec<String> {
    OwnKeys::of(constraints).primary
}

fn key_columns<'a>(
    members: impl Iterator<Item = &'a FieldConstraint>,
    ordinal: impl Fn(&FieldConstraint) -> Option<u32>,
) -> Vec<String> {
    let mut members = members.collect::<Vec<_>>();
    members.sort_by_key(|member| ordinal(member));
    members
        .into_iter()
        .map(|member| member.field.clone())
        .collect()
}

/// The columns of `schema` with their types.
pub(super) fn columns_of(schema: &CollectionSchema) -> Columns {
    schema
        .fields
        .iter()
        .map(|field| (field.name.clone(), field.data_type.clone()))
        .collect()
}

/// Resolves both sides of `constraint` to stored columns and checks that the
/// referenced ones are a key.
pub(super) fn bind(
    constraint: &mut FieldConstraint,
    owner: &Owner<'_>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Some(written) = constraint.references_table.clone() else {
        return Ok(());
    };
    let refers_to_new_table = owner.new_keys.is_some()
        && super::normalize_relation_name(written.trim(), context)?
            .eq_ignore_ascii_case(owner.table);
    let table = if refers_to_new_table {
        owner.table.to_owned()
    } else {
        resolve_relation_name(&written, catalog, context)?
    };
    let new_keys = owner.new_keys.filter(|_| refers_to_new_table);
    let target_columns = if table.eq_ignore_ascii_case(owner.table) {
        owner.columns.to_vec()
    } else {
        let schema = catalog
            .get_schema(&table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.clone()))?;
        columns_of(&schema)
    };

    let fields = std::iter::once(&constraint.field)
        .chain(further(constraint).map(|column| &column.field))
        .map(|field| column(owner.columns, field))
        .collect::<Result<Vec<_>, _>>()?;
    let targets: Vec<String> = if let Some(first) = &constraint.references_field {
        std::iter::once(first)
            .chain(further(constraint).filter_map(|column| column.references_field.as_ref()))
            .cloned()
            .collect()
    } else {
        let key = new_keys.map_or_else(
            || primary_key(&catalog.get_constraints(&table)),
            |keys| keys.primary.clone(),
        );
        if key.is_empty() {
            return Err(DiagnosticError::new(
                "42704",
                format!(
                    "there is no primary key for referenced table \"{}\"",
                    local_name(&table)
                ),
            )
            .into());
        }
        key.iter()
            .map(|field| ColumnIdentifierPath::stored_field_key(field))
            .collect()
    };
    if targets.len() != fields.len() {
        return Err(invalid(
            "number of referencing and referenced columns for foreign key disagree".to_owned(),
        ));
    }
    let targets = targets
        .iter()
        .map(|field| column(&target_columns, field))
        .collect::<Result<Vec<_>, _>>()?;
    let names = targets
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    if names
        .iter()
        .enumerate()
        .any(|(at, name)| names[..at].contains(name))
    {
        return Err(invalid(
            "foreign key referenced-columns list must not contain duplicates".to_owned(),
        ));
    }
    let is_key = new_keys.map_or_else(
        || catalog.has_unique_key_over(&table, &names, None),
        |keys| {
            keys.unique.iter().any(|key| {
                key.len() == names.len()
                    && key.iter().all(|column| {
                        names
                            .iter()
                            .any(|name| ColumnIdentifierPath::same_stored_field(name, column))
                    })
            })
        },
    );
    if !is_key {
        return Err(invalid(format!(
            "there is no unique constraint matching given keys for referenced table \"{}\"",
            local_name(&table)
        )));
    }
    store(constraint, owner.table, table, &fields, &targets)
}

fn store(
    constraint: &mut FieldConstraint,
    owner: &str,
    table: String,
    fields: &[(String, DataType)],
    targets: &[(String, DataType)],
) -> Result<(), CassieError> {
    for ((field, referencing), (key, referenced)) in fields.iter().zip(targets) {
        if !foreign_key_comparable(referencing, referenced) {
            let name = constraint.foreign_key_constraint_name(owner);
            return Err(
                incomparable_foreign_key(&name, (field, referencing), (key, referenced)).into(),
            );
        }
    }
    let mut names = fields
        .iter()
        .zip(targets)
        .map(|((field, _), (key, _))| (field, key));
    if let Some((field, key)) = names.next() {
        constraint.field.clone_from(field);
        constraint.references_field = Some(key.clone());
    }
    let further = constraint
        .foreign_key_terms
        .iter_mut()
        .flat_map(|terms| &mut terms.further_columns);
    for (column, (field, key)) in further.zip(names) {
        column.field.clone_from(field);
        column.references_field = Some(key.clone());
    }
    constraint.references_table = Some(table);
    super::temporary_references::check_key(owner, constraint)
}

fn further(
    constraint: &FieldConstraint,
) -> impl Iterator<Item = &cassie_core::catalog::foreign_key::ForeignKeyColumn> {
    constraint
        .foreign_key_terms
        .iter()
        .flat_map(|terms| &terms.further_columns)
}

fn column(
    columns: &[(String, DataType)],
    written: &str,
) -> Result<(String, DataType), CassieError> {
    columns
        .iter()
        .find(|(name, _)| ColumnIdentifierPath::reference_matches_stored(written.trim(), name))
        .cloned()
        .ok_or_else(|| {
            DiagnosticError::new(
                "42703",
                format!("column \"{written}\" referenced in foreign key constraint does not exist"),
            )
            .into()
        })
}

fn invalid(message: String) -> CassieError {
    DiagnosticError::new("42830", message).into()
}
