use std::collections::BTreeSet;

use cassie_mutations::write::referential_action::{
    referenced_key_detail, referenced_row_message, ForeignKeyAction,
};

use super::{check_timeout, Cassie, CassieSession, QueryError};
use crate::app::foreign_key_checks::column_value_key;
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
    fn defers_no_action(&self) -> bool {
        self.session
            .is_some_and(|session| session.defer_foreign_keys)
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

fn stored_value_is_sql_null(
    cassie: &Cassie,
    collection: &str,
    field: &str,
    value: &serde_json::Value,
) -> bool {
    let schema = cassie.catalog.get_schema(collection);
    crate::app::field_value_is_sql_null(Some(value), schema.as_ref(), field)
}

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
    let scope = ReferentialScope {
        cassie,
        session: None,
        controls: &controls,
        children: &ChildRows::default(),
    };
    match delete_existing_row(&scope, table, row_id, payload)
        .map_err(cassie_runtime::CassieError::from)?
    {
        DeleteOutcome::Deleted(deleted) => Ok(deleted),
        DeleteOutcome::Restricted(error) => Err(error.into()),
    }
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let old_value = before.get(reference_field);
        let new_value = after.get(reference_field);
        if old_value == new_value {
            continue;
        }
        let Some(old_value) = old_value else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, old_value) {
            continue;
        }
        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: old_value,
            },
        )?;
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let Some(parent_value) = object.get(reference_field) else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, parent_value) {
            continue;
        }
        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: parent_value,
            },
        )?;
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
            ForeignKeyAction::NoAction if scope.defers_no_action() => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Ok(Some(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    table,
                    (reference_field, parent_value),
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let Some(parent_value) = object.get(reference_field) else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, parent_value) {
            continue;
        }
        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: parent_value,
            },
        )?;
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let Some(parent_value) = object.get(reference_field) else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, parent_value) {
            continue;
        }

        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: parent_value,
            },
        )?;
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
                let value = stored_by_action(scope, &child_table, &constraint, action);
                let update = if matches!(action, ForeignKeyAction::SetNull) {
                    ChildReferenceUpdate::SqlNull
                } else {
                    ChildReferenceUpdate::Value(&value)
                };
                set_child_reference_values(
                    scope,
                    &child_table,
                    &constraint.field,
                    child_rows,
                    update,
                )?;
            }
            ForeignKeyAction::NoAction if scope.defers_no_action() => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Err(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    table,
                    (reference_field, parent_value),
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let old_value = before.get(reference_field);
        let new_value = after.get(reference_field);
        if old_value == new_value {
            continue;
        }
        let Some(old_value) = old_value else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, old_value) {
            continue;
        }
        if matches!(
            ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()),
            ForeignKeyAction::NoAction
        ) && new_value.is_some_and(|new_value| {
            let schema = scope.cassie.catalog.get_schema(table);
            column_value_key(schema.as_ref(), reference_field, new_value)
                == column_value_key(schema.as_ref(), reference_field, old_value)
        }) {
            continue;
        }
        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: old_value,
            },
        )?;
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()) {
            ForeignKeyAction::Cascade
            | ForeignKeyAction::SetNull
            | ForeignKeyAction::SetDefault => {}
            ForeignKeyAction::NoAction if scope.defers_no_action() => {}
            refused @ (ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => {
                return Err(referenced_row_error(
                    refused,
                    &constraint.foreign_key_constraint_name(&child_table),
                    &child_table,
                    table,
                    (reference_field, old_value),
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
        let Some(reference_field) = constraint.references_field.as_deref() else {
            continue;
        };
        let old_value = before.get(reference_field);
        let new_value = after.get(reference_field);
        if old_value == new_value {
            continue;
        }
        let Some(old_value) = old_value else {
            continue;
        };
        if stored_value_is_sql_null(scope.cassie, table, reference_field, old_value) {
            continue;
        }
        let child_rows = referencing_rows(
            scope,
            &child_table,
            &constraint,
            &ParentKey {
                table,
                column: reference_field,
                value: old_value,
            },
        )?;
        if child_rows.is_empty() {
            continue;
        }

        match ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()) {
            ForeignKeyAction::Cascade => {
                if let Some(new_value) = new_value {
                    set_child_reference_values(
                        scope,
                        &child_table,
                        &constraint.field,
                        child_rows,
                        ChildReferenceUpdate::Value(new_value),
                    )?;
                } else {
                    set_child_reference_values(
                        scope,
                        &child_table,
                        &constraint.field,
                        child_rows,
                        ChildReferenceUpdate::SqlNull,
                    )?;
                }
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {
                let action = ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref());
                let value = stored_by_action(scope, &child_table, &constraint, action);
                let update = if matches!(action, ForeignKeyAction::SetNull) {
                    ChildReferenceUpdate::SqlNull
                } else {
                    ChildReferenceUpdate::Value(&value)
                };
                set_child_reference_values(
                    scope,
                    &child_table,
                    &constraint.field,
                    child_rows,
                    update,
                )?;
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

#[derive(Clone, Copy)]
enum ChildReferenceUpdate<'a> {
    Value(&'a serde_json::Value),
    SqlNull,
}

fn set_child_reference_values(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    child_field: &str,
    child_rows: Vec<cassie_storage::adapter::DocumentRef>,
    update: ChildReferenceUpdate<'_>,
) -> Result<(), QueryError> {
    let sql_null = serde_json::Value::Null;
    let (value, set_sql_null) = match update {
        ChildReferenceUpdate::Value(value) => (value, false),
        ChildReferenceUpdate::SqlNull => (&sql_null, true),
    };
    for child in child_rows {
        check_timeout(scope.controls)?;
        if scope.changed_by_earlier_query(child_table, &child.id) {
            continue;
        }
        let mut payload =
            child.payload.as_object().cloned().ok_or_else(|| {
                QueryError::General("stored row payload must be object".to_string())
            })?;
        let child_schema = scope.cassie.catalog.get_schema(child_table);
        let json_field = child_schema
            .as_ref()
            .and_then(|schema| schema.fields.iter().find(|field| field.name == child_field));
        if set_sql_null
            && json_field.is_some_and(|field| {
                matches!(
                    field.data_type,
                    crate::types::DataType::Json | crate::types::DataType::Jsonb
                )
            })
        {
            if let Some(field_name) = json_field.map(|field| field.name.as_str()) {
                payload.remove(field_name);
            }
        } else if let Some(field_name) = json_field.map(|field| field.name.as_str()) {
            payload.insert(field_name.to_string(), value.clone());
        } else {
            payload.insert(child_field.to_string(), value.clone());
        }
        let mut payload = serde_json::Value::Object(payload);
        scope
            .cassie
            .discard_stale_vector_embeddings(child_table, &mut payload, [child_field]);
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

/// The value that `SET NULL` or `SET DEFAULT` stores in the referencing column.
/// Its default may be held by another record of the column than the one with
/// this key.
fn stored_by_action(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    constraint: &crate::catalog::FieldConstraint,
    action: ForeignKeyAction,
) -> serde_json::Value {
    let default_value = matches!(action, ForeignKeyAction::SetDefault)
        .then(|| {
            constraint.default_value.clone().or_else(|| {
                scope
                    .cassie
                    .catalog
                    .get_constraints(child_table)
                    .into_iter()
                    .filter(|other| other.field == constraint.field)
                    .find_map(|other| other.default_value)
            })
        })
        .flatten();
    action.update_value(default_value.as_ref())
}

fn referenced_row_error(
    action: ForeignKeyAction,
    constraint_name: &str,
    child_table: &str,
    table: &str,
    (reference_field, value): (&str, &serde_json::Value),
) -> QueryError {
    let message = referenced_row_message(constraint_name, child_table, table, reference_field);
    let state = if action == ForeignKeyAction::Restrict {
        "23001"
    } else {
        "23503"
    };
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(state, message)
            .with_detail(referenced_key_detail(reference_field, value, child_table))
            .with_constraint(child_table, constraint_name)
            .into(),
    )
}
