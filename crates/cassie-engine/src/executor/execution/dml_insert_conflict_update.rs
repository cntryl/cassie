//! `ON CONFLICT DO UPDATE`: the conflicting row's update.

use super::super::dml_missing_row::claim_row;
use super::conflict::{excluded_local_args, find_insert_conflict_row_id};
use super::{
    apply_update_value, dml_referential_actions, filter, inserted_row_to_batch_row, BatchRow,
    CassieSession, CollectionSchema, Expr, FunctionMeta, HashMap, InsertExecutionContext,
    QueryError, Value,
};

#[path = "dml_insert_conflict_action.rs"]
mod action;

/// Like PostgreSQL, one INSERT ... ON CONFLICT DO UPDATE may not affect the
/// same row twice, whether it inserted that row earlier in the statement or
/// already updated it, nor one that an earlier query of the statement changed.
pub(super) fn reject_second_conflict_update(
    context: &InsertExecutionContext<'_>,
    conflict_id: &str,
    affected_row_ids: &std::collections::HashSet<String>,
) -> Result<(), QueryError> {
    cassie_mutations::reject_second_conflict_update(conflict_id, affected_row_ids)
        .map_err(map_conflict_decision_error)?;
    if claim_row(context.session, &context.schema.collection, conflict_id)? {
        return Ok(());
    }
    Err(map_conflict_decision_error(
        cassie_mutations::ConflictDecisionError::CardinalityViolation,
    ))
}

pub(super) fn resolve_autocommit_insert_conflict(
    context: &InsertExecutionContext<'_>,
    payload: &serde_json::Value,
    original_error: cassie_runtime::CassieError,
    affected_row_ids: &std::collections::HashSet<String>,
) -> Result<Option<String>, QueryError> {
    let on_conflict = context
        .statement
        .on_conflict
        .as_ref()
        .expect("conflict clause checked by caller");
    let conflict_id = find_insert_conflict_row_id(
        context.cassie,
        context.session,
        context.statement,
        payload,
        context.schema,
        context.controls,
    )?;
    let decision = cassie_mutations::decide_insert_conflict(
        Some(&on_conflict.action),
        !on_conflict.target_fields.is_empty(),
        conflict_id.as_deref(),
        true,
        affected_row_ids,
    )
    .map_err(map_conflict_decision_error)?;
    match decision {
        cassie_mutations::InsertConflictDecision::DoNothing => Ok(None),
        cassie_mutations::InsertConflictDecision::DoUpdate(conflict_id) => {
            let crate::sql::ast::InsertConflictAction::DoUpdate {
                assignments,
                filter,
                ..
            } = &on_conflict.action
            else {
                unreachable!("only DO UPDATE decisions carry a conflicting row")
            };
            execute_insert_conflict_update(
                context,
                payload,
                conflict_id,
                assignments,
                filter.as_ref(),
            )
        }
        cassie_mutations::InsertConflictDecision::PropagateUniqueViolation
        | cassie_mutations::InsertConflictDecision::Insert => {
            // The violation is on a key other than the ON CONFLICT target, so
            // it stands, and keeps its 23505 SQLSTATE.
            Err(QueryError::from(original_error))
        }
    }
}

fn map_conflict_decision_error(error: cassie_mutations::ConflictDecisionError) -> QueryError {
    match error {
        cassie_mutations::ConflictDecisionError::CardinalityViolation => {
            QueryError::Cassie(cassie_runtime::CassieError::CardinalityViolation(
                "ON CONFLICT DO UPDATE command cannot affect row a second time".to_string(),
            ))
        }
        cassie_mutations::ConflictDecisionError::ConflictWithoutClause => {
            QueryError::General("INSERT conflict detected without ON CONFLICT clause".to_string())
        }
    }
}

struct ConflictAssignmentContext<'a> {
    existing_row: &'a BatchRow,
    excluded_args: &'a HashMap<String, Value>,
    params: &'a [Value],
    user_functions: &'a HashMap<String, FunctionMeta>,
    session: Option<&'a CassieSession>,
    schema: &'a CollectionSchema,
    cassie: &'a crate::app::Cassie,
    table: &'a str,
}

/// Where the subqueries of the action run.
fn write_scope<'a>(
    context: &'a InsertExecutionContext<'_>,
    children: &'a dml_referential_actions::ChildRows,
) -> super::super::dml_joined::ExecutionScope<'a> {
    super::super::dml_joined::ExecutionScope {
        cassie: context.cassie,
        session: context.session,
        params: context.params,
        user_functions: context.user_functions,
        controls: context.expression_controls,
        children,
    }
}

/// Whether the `DO UPDATE ... WHERE` condition holds for the conflicting row.
fn conflict_filter_holds(
    context: &InsertExecutionContext<'_>,
    conflict_filter: Option<&Expr>,
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
) -> Result<bool, QueryError> {
    let Some(filter_expr) = conflict_filter else {
        return Ok(true);
    };
    if super::super::dml_table_routines::runs_subqueries(filter_expr, context.user_functions) {
        return match action::evaluate(context, existing_row, excluded_args, filter_expr)? {
            Value::Bool(holds) => Ok(holds),
            Value::Null => Ok(false),
            _ => Err(QueryError::General(
                "argument of WHERE must be type boolean".into(),
            )),
        };
    }
    let filter_expr = crate::executor::execution::resolve_statement_exists(
        context.cassie,
        context.session,
        filter_expr,
        context.user_functions,
        context.params,
        context.expression_controls,
    )?;
    filter::eval_scalar(
        existing_row,
        &filter_expr,
        context.params,
        None,
        context.user_functions,
        Some(excluded_args),
        context.session,
    )?
    .is_true()
}

/// What one `SET (...) = (SELECT ...)` returns for the row. It runs once for
/// the statement when it takes nothing from the rows, and its names are checked
/// before the first run.
fn row_values(
    context: &InsertExecutionContext<'_>,
    scope: &super::super::dml_joined::ExecutionScope<'_>,
    position: usize,
    assignment: &crate::sql::ast::RowSubqueryAssignment,
    outer: &BatchRow,
) -> Result<super::SharedValues, QueryError> {
    let run = context.run_once.rows.borrow().get(&position).cloned();
    match run {
        Some(Some(values)) => return Ok(values),
        Some(None) => {}
        None => action::refuse_unreadable_names(context, &assignment.query)?,
    }
    let values = std::rc::Rc::new(super::super::dml_row_subquery::evaluate_row_subquery(
        scope, assignment, outer,
    )?);
    let mut run_once = context.run_once.rows.borrow_mut();
    run_once.entry(position).or_insert_with(|| {
        action::takes_nothing_from_rows(context, &assignment.query)
            .then(|| std::rc::Rc::clone(&values))
    });
    Ok(values)
}

/// Assigns each `SET (...) = (SELECT ...)` result into `payload`. The row has
/// the names that `SET column = (SELECT ...)` sees, so that both refuse a
/// column named without its table.
fn apply_row_subqueries(
    context: &InsertExecutionContext<'_>,
    row_subqueries: &[crate::sql::ast::RowSubqueryAssignment],
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
    payload: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), QueryError> {
    if row_subqueries.is_empty() {
        return Ok(());
    }
    let outer = &action::outer_row(context, existing_row, excluded_args);
    let children = dml_referential_actions::ChildRows::default();
    let scope = write_scope(context, &children);
    for (position, assignment) in row_subqueries.iter().enumerate() {
        let values = row_values(context, &scope, position, assignment, outer)?;
        for (column, value) in assignment.columns.iter().zip(values.values()) {
            apply_update_value(payload, column, value, context.schema, context.session)?;
        }
    }
    Ok(())
}

/// The existing row with `EXCLUDED` and the target alias as qualifiers, for
/// outer references of a `SET (...) = (SELECT ...)` subquery.
fn subquery_outer_row(
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
    statement: &crate::sql::ast::InsertStatement,
) -> BatchRow {
    let (mut values, mut aliases) = existing_row.clone().into_parts();
    if let Some(alias) = statement.alias.as_deref() {
        for (index, (field, _)) in values.iter().enumerate() {
            aliases.push((format!("{alias}.{field}").into(), index));
        }
    }
    values.extend(
        excluded_args
            .iter()
            .map(|(name, value)| (name.into(), value.clone())),
    );
    BatchRow::with_aliases(values, aliases)
}

/// The conflicting row's payload with the `SET` assignments applied. Their
/// subqueries read the data as the statement began, also after a wait.
fn resolved_conflict_payload(
    context: &InsertExecutionContext<'_>,
    current: &serde_json::Value,
    assignments: &[(String, Expr)],
    assignment_context: &ConflictAssignmentContext<'_>,
) -> Result<serde_json::Map<String, serde_json::Value>, QueryError> {
    let (_read, _overlay) =
        crate::executor::execution::entrypoints::enter_statement_read(context.expression_controls);
    merged_conflict_payload(context, current, assignments, assignment_context)
}

/// The conflicting row as it is once this statement owns it.
fn claimed_row(
    context: &InsertExecutionContext<'_>,
    conflict_id: &str,
) -> Result<cassie_storage::adapter::DocumentRef, QueryError> {
    if let Some(claim_row) = context.claim_row {
        claim_row(conflict_id)?;
    }
    context
        .cassie
        .get_document_for_session(context.session, &context.statement.table, conflict_id)?
        .ok_or_else(|| {
            QueryError::General(format!(
                "conflicting row '{conflict_id}' was not found in '{}'",
                context.statement.table
            ))
        })
}

pub(super) fn execute_insert_conflict_update(
    context: &InsertExecutionContext<'_>,
    payload: &serde_json::Value,
    conflict_id: &str,
    assignments: &[(String, Expr)],
    conflict_filter: Option<&Expr>,
) -> Result<Option<String>, QueryError> {
    let current = claimed_row(context, conflict_id)?;
    let existing_row = conflict_existing_row(
        conflict_id,
        context.schema,
        &current.payload,
        &context.statement.table,
    );
    let existing_row =
        crate::executor::scan::hydrate_character_arrays(existing_row, context.controls)?;
    let _type_memory = context
        .controls
        .reserve_query_memory(crate::executor::batch::row_type_bytes([&existing_row]))?;
    let proposed = if context.apply_defaults {
        std::borrow::Cow::Owned(context.cassie.payload_with_column_defaults(
            &context.statement.table,
            payload,
            context.session,
        )?)
    } else {
        std::borrow::Cow::Borrowed(payload)
    };
    let excluded = excluded_local_args(&proposed, context.schema, context.controls)?;
    let excluded_args = &excluded.values;
    let filter_holds = {
        let (_read, _overlay) = crate::executor::execution::entrypoints::enter_statement_read(
            context.expression_controls,
        );
        conflict_filter_holds(context, conflict_filter, &existing_row, excluded_args)?
    };
    if !filter_holds {
        return Ok(None);
    }
    let assignment_context = ConflictAssignmentContext {
        existing_row: &existing_row,
        excluded_args,
        params: context.params,
        user_functions: context.user_functions,
        session: context.session,
        schema: context.schema,
        cassie: context.cassie,
        table: &context.statement.table,
    };
    let mut merged_payload =
        resolved_conflict_payload(context, &current.payload, assignments, &assignment_context)?;
    let row_subqueries = context
        .statement
        .on_conflict
        .as_ref()
        .map_or(&[][..], |clause| clause.update_row_subqueries.as_slice());
    apply_row_subqueries(
        context,
        row_subqueries,
        &existing_row,
        excluded_args,
        &mut merged_payload,
    )?;
    let mut merged_payload = serde_json::Value::Object(merged_payload);
    context.cassie.discard_stale_vector_embeddings(
        context.session,
        &context.statement.table,
        &mut merged_payload,
        assignments.iter().map(|(field, _)| field.as_str()).chain(
            row_subqueries
                .iter()
                .flat_map(|assignment| assignment.columns.iter().map(String::as_str)),
        ),
    )?;
    let prepared = context
        .cassie
        .prepare_document_write_for_session(
            context.session,
            &context.statement.table,
            merged_payload,
            false,
            Some(conflict_id),
        )
        .map_err(QueryError::from)?;
    // Rows inserted since the last conflict can be children too.
    let children = dml_referential_actions::ChildRows::default();
    dml_referential_actions::update_existing_row(
        &context.referential(&children),
        &context.statement.table,
        conflict_id,
        &current.payload,
        prepared,
    )?;
    if let Some(images) = context.conflict_images {
        images
            .borrow_mut()
            .insert(conflict_id.to_string(), current.payload);
    }
    Ok(Some(conflict_id.to_string()))
}

fn conflict_existing_row(
    row_id: &str,
    schema: &CollectionSchema,
    payload: &serde_json::Value,
    table: &str,
) -> BatchRow {
    let mut row = inserted_row_to_batch_row(row_id, schema, payload);
    crate::executor::scan::attach_types([&mut row], Some(schema));
    let types = row.shared_data_types();
    let (values, mut aliases) = row.into_parts();
    let local_table = crate::catalog::local_name(table);
    for (index, (field, _)) in values.iter().enumerate() {
        aliases.push((format!("{table}.{field}").into(), index));
        aliases.push((format!("{local_table}.{field}").into(), index));
    }
    BatchRow::with_aliases(values, aliases).with_optional_data_types(types)
}

fn merged_conflict_payload(
    statement_context: &InsertExecutionContext<'_>,
    current_payload: &serde_json::Value,
    assignments: &[(String, Expr)],
    context: &ConflictAssignmentContext<'_>,
) -> Result<serde_json::Map<String, serde_json::Value>, QueryError> {
    let mut merged_payload = current_payload
        .as_object()
        .cloned()
        .ok_or_else(|| QueryError::General("stored row payload must be object".to_string()))?;
    for (field, expr) in assignments {
        if expr.is_default_assignment() {
            match context
                .cassie
                .column_default_json(context.table, field, context.session)
                .map_err(QueryError::from)?
            {
                Some(value) => merged_payload.insert(field.clone(), value),
                None => merged_payload.remove(field),
            };
            continue;
        }
        let value =
            if super::super::dml_table_routines::runs_subqueries(expr, context.user_functions) {
                action::evaluate(
                    statement_context,
                    context.existing_row,
                    context.excluded_args,
                    expr,
                )?
            } else {
                conflict_assignment_value(
                    expr,
                    context.existing_row,
                    context.excluded_args,
                    context.params,
                    context.user_functions,
                    context.session,
                )?
            };
        let value = match context
            .schema
            .fields
            .iter()
            .find(|column| column.name == *field)
        {
            Some(column) if matches!(expr, Expr::StringLiteral(_)) => {
                super::super::unknown_literal_value(value, &column.data_type, context.session)?
            }
            _ => value,
        };
        apply_update_value(
            &mut merged_payload,
            field,
            &value,
            context.schema,
            context.session,
        )?;
    }
    Ok(merged_payload)
}

fn conflict_assignment_value(
    expr: &Expr,
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    match expr {
        Expr::Column(name) => Ok(excluded_args
            .get(
                &crate::sql::ColumnIdentifierPath::parse(name)
                    .map_or_else(|_| name.to_ascii_lowercase(), |column| column.lookup_key()),
            )
            .cloned()
            .or_else(|| existing_row.get(name).cloned())
            .unwrap_or(Value::Null)),
        _ => filter::evaluate_expr_value(
            existing_row,
            expr,
            params,
            None,
            user_functions,
            session,
            Some(excluded_args),
        ),
    }
}
