//! The rules of the table across `ALTER COLUMN ... TYPE`. The NOT NULL and
//! CHECK constraints of the column apply to the converted values, and a foreign
//! key needs types that compare.

use super::Context;
use crate::app::Cassie;
use crate::catalog::FieldConstraint;
use crate::executor::QueryError;
use crate::sql::ast::AlterTableOperation;
use crate::sql::binder::{assignment_casts::foreign_key_comparable, retype_check_bounds};
use crate::types::{DataType, FieldSchema};
use cassie_catalog::CollectionSchema;
use cassie_runtime::{CassieError, DiagnosticError};

/// The table as the type change leaves it.
pub(super) struct Retyped {
    schema: CollectionSchema,
    /// The constraints of the column, each CHECK bound typed for the new type,
    /// as if the constraint had been created on it.
    constraints: Vec<FieldConstraint>,
}

impl Retyped {
    /// Fails when a converted row breaks a constraint of the column.
    pub(super) fn verify(
        &self,
        table: &str,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        Cassie::validate_row_constraints_in(Some(&self.schema), table, payload, &self.constraints)
    }
}

impl Context<'_> {
    pub(super) fn retyped(
        &self,
        table: &str,
        schema: &CollectionSchema,
        field: &str,
        data_type: &DataType,
    ) -> Result<Retyped, QueryError> {
        let mut altered = schema.clone();
        let mut previous = data_type.clone();
        for stored in &mut altered.fields {
            if stored.name == field {
                previous = std::mem::replace(&mut stored.data_type, data_type.clone());
            }
        }
        let mut constraints = self.cassie.catalog.get_constraints(table);
        constraints.retain(|constraint| constraint.field == field);
        let column = FieldSchema {
            name: field.to_owned(),
            data_type: data_type.clone(),
            nullable: true,
        };
        let context = self.cassie.binding_context_for_session(self.session);
        retype_check_bounds(&mut constraints, &previous, &column, &context)?;
        Ok(Retyped {
            schema: altered,
            constraints,
        })
    }

    /// Stores the CHECK bounds that the new type has changed, so that later
    /// rows are compared as the stored ones were.
    pub(super) fn publish_checks(
        &self,
        table: &str,
        field: &str,
        retyped: &Retyped,
    ) -> Result<(), QueryError> {
        let mut constraints = self.cassie.catalog.get_constraints(table);
        let mut changed = false;
        for (constraint, next) in constraints
            .iter_mut()
            .filter(|constraint| constraint.field == field)
            .zip(&retyped.constraints)
        {
            changed |= constraint.check != next.check;
            constraint.check.clone_from(&next.check);
        }
        if changed {
            self.cassie
                .midge
                .save_constraints(table, constraints.as_slice())
                .map_err(QueryError::from)?;
            self.cassie.catalog.register_constraints(table, constraints);
        }
        Ok(())
    }
}

/// Refuses, before anything changes, a type change that leaves a foreign key
/// between types that PostgreSQL cannot compare (`42804`). All actions of the
/// statement count together, so that both ends of a key can change at once.
pub(in super::super) fn comparable_foreign_keys(
    cassie: &Cassie,
    table: &str,
    operation: &AlterTableOperation,
) -> Result<(), QueryError> {
    let mut changed = Vec::new();
    changed_types(operation, &mut changed);
    if changed.is_empty() {
        return Ok(());
    }
    let catalog = &cassie.catalog;
    let canonical = |name: &str| {
        catalog
            .get_schema(name)
            .map_or_else(|| name.to_string(), |schema| schema.collection)
    };
    let table = canonical(table);
    let new_type = |relation: &str, column: &str| {
        changed
            .iter()
            .find(|(field, _)| relation.eq_ignore_ascii_case(&table) && *field == column)
            .map(|(_, data_type)| (*data_type).clone())
    };
    let column_type = |relation: &str, column: &str| {
        new_type(relation, column).or_else(|| {
            let schema = catalog.get_schema(relation)?;
            let meta = schema.fields.into_iter().find(|meta| meta.name == column)?;
            Some(meta.data_type)
        })
    };
    for collection in catalog.list_collections_canonical() {
        let child = canonical(&collection.name);
        for constraint in catalog.get_constraints(&collection.name) {
            let (Some(parent), Some(key)) = (
                constraint.references_table.as_deref(),
                constraint.references_field.as_deref(),
            ) else {
                continue;
            };
            let parent = canonical(parent);
            if new_type(&child, &constraint.field).is_none() && new_type(&parent, key).is_none() {
                continue;
            }
            let (Some(referencing), Some(referenced)) = (
                column_type(&child, &constraint.field),
                column_type(&parent, key),
            ) else {
                continue;
            };
            if !foreign_key_comparable(&referencing, &referenced) {
                let name = constraint.foreign_key_constraint_name(&child);
                let diagnostic = DiagnosticError::new(
                    "42804",
                    format!("foreign key constraint \"{name}\" cannot be implemented"),
                )
                .with_detail(format!(
                    "Key columns \"{}\" and \"{key}\" are of incompatible types: {} and {}.",
                    constraint.field,
                    referencing.type_name(),
                    referenced.type_name()
                ));
                return Err(QueryError::Cassie(diagnostic.into()));
            }
        }
    }
    Ok(())
}

/// The columns that the statement gives a new type.
fn changed_types<'a>(
    operation: &'a AlterTableOperation,
    changed: &mut Vec<(&'a str, &'a DataType)>,
) {
    match operation {
        AlterTableOperation::AlterColumnType {
            field, data_type, ..
        } => changed.push((field.as_str(), data_type)),
        AlterTableOperation::Multiple { operations } => {
            for operation in operations {
                changed_types(operation, changed);
            }
        }
        _ => {}
    }
}
