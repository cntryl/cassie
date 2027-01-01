//! The rules of the table across `ALTER COLUMN ... TYPE`. The NOT NULL and
//! CHECK constraints of the column apply to the converted values, and a foreign
//! key needs types that compare.

use super::Context;
use crate::app::foreign_key_checks::ForeignKeyReferences;
use crate::app::Cassie;
use crate::catalog::FieldConstraint;
use crate::executor::QueryError;
use crate::sql::ast::AlterTableOperation;
use crate::sql::binder::assignment_casts::{foreign_key_comparable, incomparable_foreign_key};
use crate::sql::binder::{retype_check_bounds, retype_check_expressions};
use crate::types::{DataType, FieldSchema};
use cassie_catalog::CollectionSchema;
use cassie_ddl::constraint_lifecycle::dropped_constraint_name;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;
use cassie_storage::adapter::RowDecode;

/// The table as the type change leaves it.
pub(super) struct Retyped {
    /// The column with the declared type, which can be a domain.
    column: FieldSchema,
    pub(super) schema: CollectionSchema,
    /// The constraints of the column, each CHECK bound typed for the new type,
    /// as if the constraint had been created on it.
    pub(super) constraints: Vec<FieldConstraint>,
}

/// Whether `constraint` is of the column `field` or has a CHECK that reads it.
pub(super) fn has_rule_of(constraint: &FieldConstraint, field: &str) -> bool {
    constraint.field == field
        || constraint
            .check
            .as_ref()
            .is_some_and(|check| check.expression_reads(field))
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
    /// The rewritten table supplies the only valid parent rows. Read children
    /// through the transaction overlay so a staged deletion or replacement
    /// supersedes its stored version. Self references are checked with the
    /// other outbound constraints of the rewritten table.
    pub(super) fn validate_inbound_references(
        &self,
        parent: &CollectionSchema,
        rows: &[(String, serde_json::Value)],
        changed: &[&str],
    ) -> Result<(), QueryError> {
        if changed.is_empty() {
            return Ok(());
        }
        let catalog = &self.cassie.catalog;
        for child in catalog.list_collections_canonical() {
            self.controls.check_interruption()?;
            if child.name == parent.collection {
                continue;
            }
            let (mut keys, key_memory) =
                catalog.retain_row_constraints(&child.name, self.controls)?;
            keys.retain(|key| {
                !key.foreign_key_not_valid()
                    && changed.iter().any(|field| key.foreign_key_refers_to(field))
                    && key.references_table.as_deref().is_some_and(|table| {
                        catalog
                            .get_schema(table)
                            .is_some_and(|schema| schema.collection == parent.collection)
                    })
            });
            if keys.is_empty() {
                continue;
            }
            let (schema, _schema_memory) =
                catalog.clone_schema_with_controls(&child.name, self.controls)?;
            let check = |payload: &serde_json::Value| -> Result<(), QueryError> {
                self.controls.check_interruption()?;
                // The key directory, its semantic keys and their raw values
                // live only for this child. Admit them before collecting.
                let bytes = add(
                    mul(4, cassie_runtime::accounted::json::retained_bytes(payload)?)?,
                    mul(2, key_memory.bytes())?,
                )?;
                let _references_memory = self.controls.reserve_query_memory(bytes)?;
                let mut references = ForeignKeyReferences::default();
                references.collect(&child.name, &keys, payload, schema.as_ref())?;
                self.cassie.validate_foreign_key_references_with_rows(
                    self.session,
                    &child.name,
                    &references,
                    rows,
                    Some((parent, self.controls)),
                )?;
                #[cfg(test)]
                super::AFTER_INBOUND_CHILD.with(|slot| {
                    if let Some(cancellation) = slot.borrow_mut().take() {
                        cancellation.cancel();
                    }
                });
                Ok(())
            };
            if let Some(session) = self
                .session
                .filter(|session| session.has_truncated(child.storage_id))
            {
                let staged = session.staged_write_snapshot(&child.name);
                for (_, change) in staged.ordered_changes().iter() {
                    if let crate::app::TransactionRowChange::Upsert(payload) = change {
                        check(&payload.unpack())?;
                    }
                }
                continue;
            }
            let mut cursor = self
                .cassie
                .open_session_row_cursor(self.session, &child.name, RowDecode::Full, self.controls)?
                .ok_or_else(|| {
                    QueryError::General("missing child cursor for foreign key validation".into())
                })?;
            while let Some(document) =
                cursor.next_accounted_document(&self.cassie.midge, self.controls)?
            {
                check(&document.document().payload)?;
            }
        }
        Ok(())
    }

    /// Fails when the new type is a domain that refuses the converted value.
    pub(super) fn verify_domain(
        &self,
        retyped: &Retyped,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let column = &retyped.column;
        let value = payload
            .get(&column.name)
            .unwrap_or(&serde_json::Value::Null);
        self.cassie
            .check_added_domain_values(self.session, &column.data_type, [value])
    }

    pub(super) fn retyped(
        &self,
        table: &str,
        schema: &CollectionSchema,
        field: &str,
        data_type: &DataType,
    ) -> Result<Retyped, QueryError> {
        let mut altered = schema.clone();
        let base = data_type.flattened();
        let mut previous = base.clone();
        for stored in &mut altered.fields {
            if stored.name == field {
                previous = std::mem::replace(&mut stored.data_type, base.clone());
                stored.domain = data_type.domain().cloned();
            }
        }
        let mut constraints = self.cassie.catalog.get_constraints(table);
        constraints.retain(|constraint| has_rule_of(constraint, field));
        let column = FieldSchema {
            name: field.to_owned(),
            data_type: base.clone(),
            nullable: true,
        };
        let context = self.cassie.binding_context_for_session(self.session);
        for constraint in &mut constraints {
            if constraint.field == field {
                let constraint = std::slice::from_mut(constraint);
                retype_check_bounds(constraint, &previous, &column, &context)?;
            }
        }
        let catalog = &self.cassie.catalog;
        retype_check_expressions(
            &mut constraints,
            field,
            (schema, &altered),
            catalog,
            &context,
        )?;
        Ok(Retyped {
            column: FieldSchema {
                data_type: data_type.clone(),
                ..column
            },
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
            .filter(|constraint| has_rule_of(constraint, field))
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
    let own_constraints = catalog.get_constraints(&table);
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
            let Some(parent) = constraint.references_table.as_deref() else {
                continue;
            };
            let parent = canonical(parent);
            let columns = constraint.foreign_key_columns();
            // A key that the statement removes is not left behind.
            let own = child.eq_ignore_ascii_case(&table);
            let name = constraint.foreign_key_constraint_name(&child);
            let own_target = parent.eq_ignore_ascii_case(&table);
            let joined = columns
                .iter()
                .flat_map(|(field, key)| [own.then_some(*field), own_target.then_some(*key)])
                .flatten()
                .collect::<Vec<_>>();
            let named = |dropped: &str| {
                own && dropped_constraint_name(&table, &own_constraints, dropped).as_ref()
                    == Some(&name)
            };
            if drops_key(operation, &named, &joined) {
                continue;
            }
            for (field, key) in columns {
                if new_type(&child, field).is_none() && new_type(&parent, key).is_none() {
                    continue;
                }
                let (Some(referencing), Some(referenced)) =
                    (column_type(&child, field), column_type(&parent, key))
                else {
                    continue;
                };
                if !foreign_key_comparable(&referencing, &referenced) {
                    let diagnostic =
                        incomparable_foreign_key(&name, (field, &referencing), (key, &referenced));
                    return Err(QueryError::Cassie(diagnostic.into()));
                }
            }
        }
    }
    Ok(())
}

/// Whether the statement removes a foreign key, by a constraint name that is
/// `named` like it or with one of the columns of the altered table that the key
/// joins.
fn drops_key(
    operation: &AlterTableOperation,
    named: &dyn Fn(&str) -> bool,
    joined: &[&str],
) -> bool {
    match operation {
        AlterTableOperation::DropConstraint { name, .. } => named(name),
        AlterTableOperation::DropColumn { field, .. } => joined.contains(&field.as_str()),
        AlterTableOperation::Multiple { operations } => operations
            .iter()
            .any(|operation| drops_key(operation, named, joined)),
        _ => false,
    }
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
