use std::collections::BTreeSet;

use cassie_mutations::write::referential_action::{
    referenced_key_detail, referenced_row_message, ForeignKeyAction,
};

use super::{check_timeout, Cassie, CassieSession, QueryError};
use crate::app::foreign_key_checks::{column_value_key, stored_field_type};
use cassie_runtime::controls::QueryExecutionControls;
use child_rows::{referencing_rows, ParentKey};

mod child_rows;
mod key_changes;

pub(super) use child_rows::ChildRows;
pub(crate) use child_rows::{index_finds_reference, IndexedReference};
pub(super) use key_changes::KeyChanges;

/// The statement that changes rows, with what it has found of their children.
#[derive(Clone, Copy)]
pub(super) struct ReferentialScope<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) children: &'a ChildRows,
}

impl ReferentialScope<'_> {
    /// Whether a later check refuses what this key of `child_table` forbids.
    fn defers_no_action(
        &self,
        child_table: &str,
        constraint: &crate::catalog::FieldConstraint,
    ) -> bool {
        self.session.is_some_and(|session| {
            session.defer_foreign_keys || session.defers_foreign_key(child_table, constraint)
        })
    }

    fn changed_by_earlier_query(&self, table: &str, id: &str) -> bool {
        self.session
            .is_some_and(|session| session.changed_by_earlier_query(table, id))
    }

    /// Marks a row that an action changes. The statement claims it before it
    /// publishes, as it claims the rows that it matched itself.
    fn claim_with_statement(&self, table: &str, id: &str) {
        if let Some(session) = self.session {
            session.record_cascaded_row(table, id);
        }
    }
}

/// Deletes one document as an autocommit `DELETE` does: the row and what its
/// referential actions change are published together, and a NO ACTION key is
/// checked against the rows that are left.
pub(super) fn delete_document_with_referential_actions(
    cassie: &Cassie,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
    cancellation: cassie_runtime::controls::QueryCancellationHandle,
) -> Result<bool, cassie_runtime::CassieError> {
    let controls = QueryExecutionControls::with_cancellation(
        &cassie.runtime.limits(),
        std::time::Instant::now(),
        cancellation,
    );
    // The batch of a session writes to the database of that session only.
    let database = crate::catalog::relation_database_name(table);
    let owner = CassieSession::new("root".to_owned(), database);
    let mut batch = cassie.new_statement_batch(Some(&owner))?;
    batch.defer_foreign_keys();
    let working = cassie.with_statement_metadata_writer(batch.session())?;
    let scope = ReferentialScope {
        cassie: &working,
        session: Some(batch.session()),
        controls: &controls,
        children: &ChildRows::default(),
    };
    let deleted = match delete_existing_row(&scope, table, row_id, payload)
        .map_err(cassie_runtime::CassieError::from)?
    {
        DeleteOutcome::Deleted(deleted) => deleted,
        DeleteOutcome::Restricted(error) => return Err(error.into()),
    };
    cassie.publish_statement_batch(Some(&owner), batch, &controls)?;
    Ok(deleted)
}

pub(super) enum DeleteOutcome {
    Deleted(bool),
    Restricted(QueryError),
}

pub(super) fn delete_existing_row(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
) -> Result<DeleteOutcome, QueryError> {
    preflight_delete_actions(scope, table, payload)?;
    let mut visited = BTreeSet::new();
    if let Some(error) = find_delete_restriction(scope, table, row_id, payload, &mut visited)? {
        return Ok(DeleteOutcome::Restricted(error));
    }
    assert_no_referencing_rows(scope, table, row_id, payload)?;
    check_timeout(scope.controls)?;
    let deleted = scope
        .cassie
        .delete_document_for_session(scope.session, table, row_id)
        .map_err(QueryError::from)?;
    Ok(DeleteOutcome::Deleted(deleted))
}

fn preflight_delete_actions(
    scope: &ReferentialScope<'_>,
    table: &str,
    payload: &serde_json::Value,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let Some(session) = scope
        .session
        .filter(|session| session.is_transaction_active())
    else {
        return Ok(());
    };

    let mut collections = BTreeSet::from([table.to_string()]);
    let mut visited = BTreeSet::new();
    collect_delete_action_collections(scope, table, payload, &mut collections, &mut visited)?;
    let collections = collections.into_iter().collect::<Vec<_>>();
    session
        .preflight_transaction_collections(&collections)
        .map_err(QueryError::from)
}

fn preflight_update_actions(
    scope: &ReferentialScope<'_>,
    table: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
    collections: &mut BTreeSet<String>,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Ok(());
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        if !changes_key(&constraint, before, after) {
            continue;
        }
        let Some(parent) = parent_key(scope.cassie, table, &constraint, before) else {
            continue;
        };
        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        if child_rows.is_empty() {
            continue;
        }

        if matches!(
            ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()),
            ForeignKeyAction::Cascade | ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault
        ) {
            collections.insert(child_table);
        }
    }

    Ok(())
}

fn find_delete_restriction(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
    visited: &mut BTreeSet<(String, String)>,
) -> Result<Option<QueryError>, QueryError> {
    check_timeout(scope.controls)?;
    if !visited.insert((table.to_string(), row_id.to_string())) {
        return Ok(None);
    }
    let Some(object) = payload.as_object() else {
        return Ok(None);
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        let Some(parent) = parent_key(scope.cassie, table, &constraint, object) else {
            continue;
        };
        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        let child_rows = without_deleted_row(child_rows, &child_table, table, row_id);
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref()) {
            ForeignKeyAction::Cascade => {
                for child in child_rows {
                    if let Some(error) = find_delete_restriction(
                        scope,
                        &child_table,
                        &child.id,
                        &child.payload,
                        visited,
                    )? {
                        return Ok(Some(error));
                    }
                }
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {}
            ForeignKeyAction::NoAction if scope.defers_no_action(&child_table, &constraint) => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Ok(Some(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    &parent,
                )));
            }
        }
    }

    Ok(None)
}

fn collect_delete_action_collections(
    scope: &ReferentialScope<'_>,
    table: &str,
    payload: &serde_json::Value,
    collections: &mut BTreeSet<String>,
    visited: &mut BTreeSet<(String, String)>,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let key = (table.to_string(), payload.to_string());
    if !visited.insert(key) {
        return Ok(());
    }
    let Some(object) = payload.as_object() else {
        return Ok(());
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        let Some(parent) = parent_key(scope.cassie, table, &constraint, object) else {
            continue;
        };
        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref()) {
            ForeignKeyAction::Cascade => {
                collections.insert(child_table.clone());
                for child in child_rows {
                    collect_delete_action_collections(
                        scope,
                        &child_table,
                        &child.payload,
                        collections,
                        visited,
                    )?;
                }
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {
                collections.insert(child_table);
            }
            ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => {}
        }
    }

    Ok(())
}

fn assert_no_referencing_rows(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
) -> Result<(), QueryError> {
    let mut visited = BTreeSet::new();
    apply_delete_actions(scope, table, row_id, payload, &mut visited)
}

fn apply_delete_actions(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
    visited: &mut BTreeSet<(String, String)>,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let key = (table.to_string(), row_id.to_string());
    if !visited.insert(key) {
        return Ok(());
    }
    let Some(object) = payload.as_object() else {
        return Ok(());
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        let Some(parent) = parent_key(scope.cassie, table, &constraint, object) else {
            continue;
        };

        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        let child_rows = without_deleted_row(child_rows, &child_table, table, row_id);
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref()) {
            ForeignKeyAction::Cascade => {
                for child in child_rows {
                    check_timeout(scope.controls)?;
                    if scope.changed_by_earlier_query(&child_table, &child.id) {
                        continue;
                    }
                    apply_delete_actions(scope, &child_table, &child.id, &child.payload, visited)?;
                    check_timeout(scope.controls)?;
                    scope.claim_with_statement(&child_table, &child.id);
                    scope
                        .cassie
                        .delete_document_for_session(scope.session, &child_table, &child.id)
                        .map_err(QueryError::from)?;
                }
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {
                let action = ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref());
                let updates = stored_by_action(scope, &child_table, &constraint, action);
                set_child_reference_values(scope, &child_table, child_rows, &updates)?;
            }
            ForeignKeyAction::NoAction if scope.defers_no_action(&child_table, &constraint) => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Err(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    &parent,
                ));
            }
        }
    }

    Ok(())
}

fn assert_referenced_values_can_change(
    scope: &ReferentialScope<'_>,
    table: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Ok(());
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        if !changes_key(&constraint, before, after) {
            continue;
        }
        let Some(parent) = parent_key(scope.cassie, table, &constraint, before) else {
            continue;
        };
        if matches!(
            ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()),
            ForeignKeyAction::NoAction
        ) && keeps_equal_key(scope.cassie, &parent, after)?
        {
            continue;
        }
        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()) {
            ForeignKeyAction::Cascade
            | ForeignKeyAction::SetNull
            | ForeignKeyAction::SetDefault => {}
            ForeignKeyAction::NoAction if scope.defers_no_action(&child_table, &constraint) => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Err(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    &parent,
                ));
            }
        }
    }

    Ok(())
}

fn apply_referenced_update_actions(
    scope: &ReferentialScope<'_>,
    table: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Ok(());
    };

    for (child_table, constraint) in referencing_constraints(scope, table)? {
        check_timeout(scope.controls)?;
        if !changes_key(&constraint, before, after) {
            continue;
        }
        let Some(parent) = parent_key(scope.cassie, table, &constraint, before) else {
            continue;
        };
        let child_rows = referencing_rows(scope, &child_table, &constraint, &parent)?;
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()) {
            ForeignKeyAction::Cascade => {
                let updates = cascaded_values(scope, (&child_table, &constraint), table, after)?;
                set_child_reference_values(scope, &child_table, child_rows, &updates)?;
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {
                let action = ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref());
                let updates = stored_by_action(scope, &child_table, &constraint, action);
                set_child_reference_values(scope, &child_table, child_rows, &updates)?;
            }
            ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => {}
        }
    }

    Ok(())
}

/// Updates one row and runs the actions of its changed keys at once. A statement
/// that writes several rows defers them with [`KeyChanges`].
pub(super) fn update_existing_row(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    before: &serde_json::Value,
    after: serde_json::Value,
) -> Result<cassie_storage::adapter::DocumentRef, QueryError> {
    assert_referenced_values_can_change(scope, table, before, &after)?;
    preflight_update(scope, table, before, &after)?;
    let document = write_updated_row(scope, table, row_id, after)?;
    apply_referenced_update_actions(scope, table, before, &document.payload)?;
    Ok(document)
}

/// Checks that the transaction can write `table` and every table that an action
/// of the update changes.
fn preflight_update(
    scope: &ReferentialScope<'_>,
    table: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> Result<(), QueryError> {
    if !scope
        .session
        .is_some_and(CassieSession::is_transaction_active)
    {
        return Ok(());
    }
    let mut collections = BTreeSet::from([table.to_string()]);
    preflight_update_actions(scope, table, before, after, &mut collections)?;
    preflight_collections(scope, collections)
}

fn preflight_collections(
    scope: &ReferentialScope<'_>,
    collections: BTreeSet<String>,
) -> Result<(), QueryError> {
    let Some(session) = scope
        .session
        .filter(|session| session.is_transaction_active())
    else {
        return Ok(());
    };
    let collections = collections.into_iter().collect::<Vec<_>>();
    session
        .preflight_transaction_collections(&collections)
        .map_err(QueryError::from)
}

/// Stores the new version of a row and returns it as it was stored.
fn write_updated_row(
    scope: &ReferentialScope<'_>,
    table: &str,
    row_id: &str,
    after: serde_json::Value,
) -> Result<cassie_storage::adapter::DocumentRef, QueryError> {
    scope
        .cassie
        .put_prepared_document_for_session(scope.session, table, row_id.to_string(), after)
        .map_err(QueryError::from)?;
    let document = scope
        .cassie
        .get_document_for_session(scope.session, table, row_id)
        .map_err(QueryError::from)?
        .ok_or_else(|| {
            QueryError::General(format!("updated row '{row_id}' was not found in '{table}'"))
        })?;
    scope
        .children
        .changed(scope.cassie, table, row_id, &document.payload);
    Ok(document)
}

fn referencing_constraints(
    scope: &ReferentialScope<'_>,
    referenced_table: &str,
) -> Result<Vec<(String, crate::catalog::FieldConstraint)>, cassie_runtime::CassieError> {
    let mut out = Vec::new();
    scope.cassie.catalog.visit_referencing_constraints(
        referenced_table,
        scope.controls,
        |collection, constraint| {
            out.push((collection.name.clone(), constraint.clone()));
            Ok(())
        },
    )?;
    Ok(out)
}

/// Drops the row being deleted from its own referencing rows: a row that
/// references itself is removed with the parent and does not block it.
fn without_deleted_row(
    child_rows: Vec<cassie_storage::adapter::DocumentRef>,
    child_table: &str,
    table: &str,
    row_id: &str,
) -> Vec<cassie_storage::adapter::DocumentRef> {
    if !crate::catalog::name_matches(child_table, table) {
        return child_rows;
    }
    child_rows
        .into_iter()
        .filter(|child| child.id != row_id)
        .collect()
}

/// Gives the columns of `updates` new values in every one of `child_rows`.
/// `None` is SQL NULL.
fn set_child_reference_values(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    child_rows: Vec<cassie_storage::adapter::DocumentRef>,
    updates: &[(&str, Option<serde_json::Value>)],
) -> Result<(), QueryError> {
    let child_schema = scope.cassie.catalog.get_schema(child_table);
    for child in child_rows {
        check_timeout(scope.controls)?;
        if scope.changed_by_earlier_query(child_table, &child.id) {
            continue;
        }
        let mut payload =
            child.payload.as_object().cloned().ok_or_else(|| {
                QueryError::General("stored row payload must be object".to_string())
            })?;
        for (child_field, value) in updates {
            let field = child_schema.as_ref().and_then(|schema| {
                schema
                    .fields
                    .iter()
                    .find(|field| field.name == *child_field)
            });
            // A JSON column holds `null` as a value, so SQL NULL is its absence.
            let absent_when_null = field.is_some_and(|field| {
                matches!(
                    field.data_type,
                    crate::types::DataType::Json | crate::types::DataType::Jsonb
                )
            });
            if value.is_none() && absent_when_null {
                payload.remove(*child_field);
            } else {
                let value = value.clone().unwrap_or(serde_json::Value::Null);
                payload.insert((*child_field).to_string(), value);
            }
        }
        let mut payload = serde_json::Value::Object(payload);
        scope.cassie.discard_stale_vector_embeddings(
            child_table,
            &mut payload,
            updates.iter().map(|(field, _)| *field),
        );
        let payload = scope
            .cassie
            .prepare_document_write_for_session(
                scope.session,
                child_table,
                payload,
                false,
                Some(&child.id),
            )
            .map_err(QueryError::from)?;
        scope.claim_with_statement(child_table, &child.id);
        update_existing_row(scope, child_table, &child.id, &child.payload, payload)?;
    }
    Ok(())
}

/// The values that `SET NULL` or `SET DEFAULT` stores in the referencing
/// columns. The default of a column may be held by another record of it than the
/// one with this key.
fn stored_by_action<'a>(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    constraint: &'a crate::catalog::FieldConstraint,
    action: ForeignKeyAction,
) -> Vec<(&'a str, Option<serde_json::Value>)> {
    let fields = constraint.foreign_key_columns().into_iter();
    if !matches!(action, ForeignKeyAction::SetDefault) {
        return fields.map(|(field, _)| (field, None)).collect();
    }
    let constraints = scope.cassie.catalog.get_constraints(child_table);
    fields
        .map(|(field, _)| {
            let default_value = constraints
                .iter()
                .filter(|other| other.field == field)
                .find_map(|other| other.default_value.as_ref());
            (field, Some(action.update_value(default_value)))
        })
        .collect()
}

/// The values that `CASCADE` stores in the referencing columns: those of the
/// parent row `after`, assigned to the types of the child's columns.
fn cascaded_values<'a>(
    scope: &ReferentialScope<'_>,
    (child_table, constraint): (&str, &'a crate::catalog::FieldConstraint),
    table: &str,
    after: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<(&'a str, Option<serde_json::Value>)>, QueryError> {
    let catalog = &scope.cassie.catalog;
    constraint
        .foreign_key_columns()
        .into_iter()
        .map(|(field, target)| {
            let types = (
                stored_field_type(catalog, table, target),
                stored_field_type(catalog, child_table, field),
            );
            let value = match (after.get(target), types) {
                (Some(value), (Some(from), Some(to))) if from != to && !value.is_null() => {
                    let value = crate::executor::scan::try_json_to_typed_value(value, &from)?;
                    let stored =
                        super::dml::value_to_json_for_field(field, &value, &to, scope.session)?;
                    Some(stored)
                }
                (value, _) => value.cloned(),
            };
            Ok((field, value))
        })
        .collect()
}

/// The key of the row `object` of `table` that `constraint` refers to. `None`
/// when it has a NULL, so that nothing can refer to it.
fn parent_key<'a>(
    cassie: &Cassie,
    table: &'a str,
    constraint: &'a crate::catalog::FieldConstraint,
    object: &'a serde_json::Map<String, serde_json::Value>,
) -> Option<ParentKey<'a>> {
    let columns = constraint
        .foreign_key_columns()
        .into_iter()
        .map(|(_, target)| target)
        .collect::<Vec<_>>();
    let schema = cassie.catalog.get_schema(table);
    let values = columns
        .iter()
        .map(|column| {
            let value = object.get(*column);
            value.filter(|_| !crate::app::field_value_is_sql_null(value, schema.as_ref(), column))
        })
        .collect::<Option<Vec<_>>>()?;
    (!values.is_empty()).then_some(ParentKey {
        table,
        columns,
        values,
    })
}

/// Whether an update writes another value in a column that `constraint` refers
/// to.
fn changes_key(
    constraint: &crate::catalog::FieldConstraint,
    before: &serde_json::Map<String, serde_json::Value>,
    after: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    constraint
        .foreign_key_columns()
        .iter()
        .any(|(_, target)| before.get(*target) != after.get(*target))
}

/// Whether the new values are equal to the old ones, such as `1.0` and `1.00`.
fn keeps_equal_key(
    cassie: &Cassie,
    parent: &ParentKey<'_>,
    after: &serde_json::Map<String, serde_json::Value>,
) -> Result<bool, cassie_runtime::CassieError> {
    let schema = cassie.catalog.get_schema(parent.table);
    for (column, old) in parent.columns.iter().zip(&parent.values) {
        let Some(new) = after.get(*column) else {
            return Ok(false);
        };
        if column_value_key(schema.as_ref(), column, new)?
            != column_value_key(schema.as_ref(), column, old)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn referenced_row_error(
    action: ForeignKeyAction,
    constraint_name: &str,
    child_table: &str,
    parent: &ParentKey<'_>,
) -> QueryError {
    let columns = parent.columns.join(", ");
    let message = referenced_row_message(constraint_name, child_table, parent.table, &columns);
    let state = if action == ForeignKeyAction::Restrict {
        "23001"
    } else {
        "23503"
    };
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(state, message)
            .with_detail(referenced_key_detail(&columns, &parent.values, child_table))
            .with_constraint(child_table, constraint_name)
            .into(),
    )
}
