use crate::app::StatementReadControls;
use std::collections::BTreeSet;

use super::dml_row_claims::{
    claim_with_wait, AdmittedJoin, RowMutation, RowWaitContext, SelectedRows,
};
use super::{
    apply_update_value, check_timeout, dml_referential_actions, filter, inserted_row_to_batch_row,
    row_id_from_batch_row, BatchRow, Cassie, CassieSession, CollectionSchema, DmlResultContext,
    Expr, FunctionMeta, HashMap, QueryError, ReturningRows, Value,
};
use crate::executor::execution::subquery_runs::Subqueries;
use cassie_mutations::write::array_assignment::{self, ArrayAssignmentError};
use cassie_mutations::write::referential_action::ForeignKeyAction;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::add;
use cassie_runtime::QueryResult;
use std::mem::size_of;

#[cfg(test)]
#[path = "dml_update_admission_tests.rs"]
mod admission_tests;

/// Initial target identities owned by this explicit READ COMMITTED statement.
pub(in crate::executor::execution) struct AdmittedUpdateRows {
    pub(super) ids: BTreeSet<String>,
    pub(super) join: Option<super::dml_row_claims::AdmittedJoin>,
    /// The rows of a statement without a join, when `WHERE` is volatile.
    selected: SelectedRows,
    pub(super) expression_read: Option<std::sync::Arc<crate::app::StatementDataRead>>,
    _target_memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
    /// Temporary claim of an autocommit statement, released when the statement ends.
    claim: Option<super::dml_row_claims::RowClaim>,
}

impl super::dml_row_claims::TemporaryOwner for AdmittedUpdateRows {
    fn temporary_owner(&self) -> Option<uuid::Uuid> {
        self.claim
            .as_ref()
            .map(super::dml_row_claims::RowClaim::owner)
    }
}

struct PreparedUpdateRow {
    row_id: String,
    before_payload: serde_json::Value,
    payload: serde_json::Value,
}

impl PreparedUpdateRow {
    fn retained_bytes(&self) -> Result<usize, QueryError> {
        use cassie_runtime::accounted::json::retained_bytes;
        Ok(add(
            add(size_of::<Self>(), self.row_id.len())?,
            add(
                retained_bytes(&self.before_payload)?,
                retained_bytes(&self.payload)?,
            )?,
        )?)
    }
}

/// Whether preparing one row gives the same result before and after another row
/// of the statement is written. Such rows need not all be held at once.
fn rows_are_independent(context: &PrepareUpdateContext<'_>) -> Result<bool, QueryError> {
    let statement = context.statement;
    if statement
        .assignments
        .iter()
        .any(|(_, value)| value.contains_subquery())
    {
        return Ok(false);
    }
    let rules = context
        .cassie
        .unique_rules(context.session, &statement.table)?;
    if rules.iter().any(|rule| {
        statement
            .assignments
            .iter()
            .any(|(column, _)| rule.may_read_column(column))
    }) {
        return Ok(false);
    }
    // Only a new value of a referenced key can reach other rows of this table,
    // through a cascade or a row that refers to it.
    let mut independent = true;
    context.cassie.catalog.visit_referencing_constraints(
        &statement.table,
        context.controls,
        |child, constraint| {
            let columns = constraint.foreign_key_columns();
            let changes_key = columns.is_empty()
                || columns.iter().any(|(_, key)| {
                    statement
                        .assignments
                        .iter()
                        .any(|(column, _)| column.eq_ignore_ascii_case(key))
                });
            let stays_outside = !child.name.eq_ignore_ascii_case(&statement.table)
                && matches!(
                    ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref()),
                    ForeignKeyAction::NoAction | ForeignKeyAction::Restrict
                );
            independent &= stays_outside || !changes_key;
            Ok(())
        },
    )?;
    Ok(independent)
}

struct PrepareUpdateContext<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    statement: &'a crate::sql::ast::UpdateStatement,
    params: &'a [Value],
    user_functions: &'a HashMap<String, FunctionMeta>,
    schema: &'a CollectionSchema,
    controls: &'a QueryExecutionControls,
    /// The assignments with stored column names.
    assignments: &'a [(String, Expr)],
}

pub(in crate::executor::execution) fn execute_update(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::UpdateStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    admitted: Option<&AdmittedUpdateRows>,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    super::dml_table_routines::check_update(&cassie.catalog, user_functions, statement)?;
    if super::dml_table_routines::update_needs_join(statement, user_functions) {
        return super::dml_joined_update::execute_joined_update(
            cassie,
            session,
            statement,
            params,
            user_functions,
            controls,
            admitted,
        );
    }
    let returning_read_controls = if expression_needs_snapshot(statement, user_functions) {
        Some(expression_read_controls(
            cassie,
            session,
            controls,
            admitted.and_then(|rows| rows.expression_read.as_deref()),
        )?)
    } else {
        None
    };
    let statement_read_controls = returning_read_controls.as_ref().unwrap_or(controls);
    let schema = update_schema(cassie, &statement.table)?;
    let subqueries = super::dml_subqueries::RowSubqueries {
        cassie,
        session,
        user_functions,
        params,
        controls: statement_read_controls,
        table: &statement.table,
        alias: statement.alias.as_deref(),
    };
    let matched_rows = matched_dml_rows(
        cassie,
        session,
        &statement.table,
        statement.filter.as_ref(),
        &subqueries,
        if admitted.is_some() {
            controls
        } else {
            statement_read_controls
        },
        admitted.map(|rows| (&rows.ids, &rows.selected)),
    )?;
    let matched_rows =
        super::dml_missing_row::claim_rows(session, &schema.collection, matched_rows)?;
    let assignments = stored_assignments(&schema, &statement.assignments);
    let mut returning = ReturningRows::new(DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "UPDATE",
        controls,
        statement_read_controls,
        returning_schema: None,
    })?;
    let prepare_context = PrepareUpdateContext {
        cassie,
        session,
        statement,
        params,
        user_functions,
        schema: &schema,
        controls,
        assignments: &assignments,
    };
    update_matched_rows(&prepare_context, &matched_rows, &mut returning)?;
    let updated_count = if returning.is_wanted() {
        returning.count()
    } else {
        matched_rows.len()
    };
    returning.finish(updated_count)
}

fn update_matched_rows(
    context: &PrepareUpdateContext<'_>,
    matched_rows: &[BatchRow],
    returning: &mut ReturningRows<'_>,
) -> Result<(), QueryError> {
    let controls = context.controls;
    let children = dml_referential_actions::ChildRows::default();
    let scope = dml_referential_actions::ReferentialScope {
        cassie: context.cassie,
        session: context.session,
        controls,
        children: &children,
    };
    if rows_are_independent(context)? {
        for row in matched_rows {
            let prepared = prepare_update_row(context, row)?;
            apply_update_row(context, prepared, returning, |id, before, after| {
                dml_referential_actions::update_existing_row(
                    &scope,
                    &context.statement.table,
                    id,
                    before,
                    after,
                )
            })?;
        }
        return Ok(());
    }
    let mut memory = controls.reserve_query_memory(0)?;
    let mut prepared_rows = Vec::new();
    for row in matched_rows {
        let prepared = prepare_update_row(context, row)?;
        memory.try_grow(prepared.retained_bytes()?)?;
        prepared_rows.push(prepared);
    }
    let mut keys = dml_referential_actions::KeyChanges::default();
    for prepared in prepared_rows {
        // The written row is charged where it is staged.
        let written = prepared.retained_bytes()?;
        apply_update_row(context, prepared, returning, |id, before, after| {
            keys.update_row(&scope, &context.statement.table, id, before, after)
        })?;
        memory.shrink_to(memory.bytes().saturating_sub(written));
    }
    keys.run_actions(&scope, &context.statement.table)
}

fn update_schema(cassie: &Cassie, table: &str) -> Result<CollectionSchema, QueryError> {
    cassie
        .catalog
        .get_schema(table)
        .ok_or_else(|| QueryError::General(format!("collection '{table}' not found")))
}

fn expression_needs_snapshot(
    statement: &crate::sql::ast::UpdateStatement,
    user_functions: &HashMap<String, FunctionMeta>,
) -> bool {
    !statement.row_subqueries.is_empty()
        || super::super::exists_projection::contains_routine_subquery(
            &statement.returning,
            user_functions,
        )
        || super::dml_table_routines::update_expressions(statement)
            .any(|expr| super::dml_table_routines::runs_subqueries(expr, user_functions))
}

/// Rebind the command-start read to the working session's overlay identity.
/// Only expression subqueries enter this view. Target rows use their fresh read.
pub(super) fn expression_read_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
    original_read: Option<&crate::app::StatementDataRead>,
) -> Result<QueryExecutionControls, QueryError> {
    if let Some((working, read)) = session.zip(original_read) {
        let rebound = working.rebind_statement_read(read, controls)?;
        return Ok(controls.with_statement_read(Some(rebound)));
    }
    crate::executor::execution::entrypoints::statement_read_controls(cassie, session, controls)
}

/// Admit UPDATE row ownership before the DML gate, at either isolation level.
/// After a wait only the initially selected rows may be rechecked and updated.
pub(in crate::executor::execution) fn admit_update_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::UpdateStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<AdmittedUpdateRows>, QueryError> {
    let Some(session) = session else {
        return Ok(None);
    };
    let admission_owner = session.with_row_admission_owner(None, controls, Ok)?;
    let temporary = admission_owner.transaction.is_none();
    let waits = if temporary {
        // Autocommit waits only when some transaction already owns rows.
        let waits = std::sync::Arc::clone(&cassie.transaction_unique_waits);
        if !waits.has_row_owners() {
            #[cfg(test)]
            admission_tests::after_skipping_initial_admission();
            return Ok(None);
        }
        waits
    } else {
        session.attach_transaction_unique_waits(std::sync::Arc::clone(
            &cassie.transaction_unique_waits,
        ));
        let Some(waits) = session.transaction_unique_waits() else {
            return Ok(None);
        };
        waits
    };
    let expression_controls = expression_needs_snapshot(statement, user_functions)
        .then(|| {
            crate::executor::execution::entrypoints::statement_read_controls(
                cassie,
                Some(session),
                controls,
            )
        })
        .transpose()?;
    let controls = expression_controls.as_ref().unwrap_or(controls);
    let (ids, selected, join) =
        initial_update_targets(cassie, session, statement, params, user_functions, controls)?;
    let target_memory = join
        .as_ref()
        .map(|_| super::dml_row_claims::reserve_target_ids(&ids, controls))
        .transpose()?;
    let mut initial = AdmittedUpdateRows {
        claim: None,
        ids,
        selected,
        join,
        _target_memory: target_memory,
        expression_read: expression_controls
            .as_ref()
            .and_then(QueryExecutionControls::statement_read)
            .cloned(),
    };
    if initial.ids.is_empty() {
        return Ok(Some(initial));
    }
    let owner = admission_owner
        .transaction
        .unwrap_or_else(uuid::Uuid::new_v4);
    initial.claim = claim_with_wait(
        waits,
        owner,
        &initial.ids,
        temporary,
        controls,
        &RowWaitContext {
            cassie,
            session,
            mutation: RowMutation::Update(statement),
            functions: user_functions,
            admission_owner,
        },
    )?;
    Ok(Some(initial))
}

fn initial_update_targets(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &crate::sql::ast::UpdateStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(BTreeSet<String>, SelectedRows, Option<AdmittedJoin>), QueryError> {
    if super::dml_table_routines::update_needs_join(statement, user_functions) {
        let join = super::dml_joined_update::initial_update_join(
            cassie,
            session,
            statement,
            params,
            user_functions,
            controls,
        )?;
        Ok((
            join.admitted_ids(false),
            SelectedRows::default(),
            Some(join),
        ))
    } else {
        let subqueries = super::dml_subqueries::RowSubqueries {
            cassie,
            session: Some(session),
            user_functions,
            params,
            controls,
            table: &statement.table,
            alias: statement.alias.as_deref(),
        };
        let rows = matched_dml_rows(
            cassie,
            Some(session),
            &statement.table,
            statement.filter.as_ref(),
            &subqueries,
            controls,
            None,
        )?;
        let ids = rows
            .iter()
            .map(row_id_from_batch_row)
            .collect::<Result<_, _>>()?;
        let filter = statement.filter.as_ref();
        let selected = SelectedRows::of(filter, &rows, &cassie.catalog, controls)?;
        Ok((ids, selected, None))
    }
}

pub(super) fn matched_dml_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    filter_expr: Option<&Expr>,
    subqueries: &super::dml_subqueries::RowSubqueries<'_>,
    controls: &QueryExecutionControls,
    admitted: Option<(&BTreeSet<String>, &SelectedRows)>,
) -> Result<Vec<BatchRow>, QueryError> {
    let request = super::dml_keyed_rows::DmlRowRequest {
        cassie,
        session,
        table,
        filter: filter_expr,
        params: subqueries.params,
    };
    if let Some((ids, selected)) = admitted {
        let rows = super::dml_keyed_rows::current_target_rows(&request, ids, controls)?;
        // The retained view of REPEATABLE READ still holds the rows that the filter
        // selected, so a second evaluation could only repeat its side effects.
        let retained = session.is_some_and(CassieSession::is_repeatable_read_write);
        return match filter_expr {
            Some(filter_expr) if !retained => subqueries.recheck(rows, filter_expr, selected),
            _ => Ok(rows),
        };
    }
    let statement_controls = crate::executor::execution::entrypoints::statement_read_controls(
        cassie, session, controls,
    )?;
    let controls = &statement_controls;
    let (_read_scope, _overlay_scope) =
        crate::executor::execution::entrypoints::enter_statement_read(controls);
    let rows = super::dml_keyed_rows::candidate_rows(&request, controls)?;
    if let Some(filter_expr) = filter_expr {
        subqueries.filter(rows, filter_expr)
    } else {
        Ok(rows)
    }
}

fn prepare_update_row(
    context: &PrepareUpdateContext<'_>,
    row: &BatchRow,
) -> Result<PreparedUpdateRow, QueryError> {
    check_timeout(context.controls)?;
    let row_id = row_id_from_batch_row(row)?;
    let current = context
        .cassie
        .get_document_for_session(context.session, &context.statement.table, &row_id)
        .map_err(QueryError::from)?
        .ok_or_else(|| {
            super::dml_missing_row::missing_row_error(
                context.session,
                &row_id,
                &context.statement.table,
            )
        })?;
    let payload = updated_payload_from_row(
        &AssignmentTarget {
            cassie: context.cassie,
            table: &context.statement.table,
            schema: context.schema,
            joined: None,
            array_targets: &context.statement.array_targets,
        },
        row,
        context.assignments,
        context.params,
        context.user_functions,
        context.session,
        &current.payload,
    )?;
    let mut payload = payload;
    context.cassie.discard_stale_vector_embeddings(
        context.session,
        &context.statement.table,
        &mut payload,
        context
            .statement
            .assignments
            .iter()
            .map(|(field, _)| field.as_str()),
    )?;
    let payload = context
        .cassie
        .prepare_document_write_for_session(
            context.session,
            &context.statement.table,
            payload,
            false,
            Some(&row_id),
        )
        .map_err(QueryError::from)?;
    Ok(PreparedUpdateRow {
        row_id,
        before_payload: current.payload,
        payload,
    })
}

/// The relation an assignment list writes.
pub(super) struct AssignmentTarget<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) table: &'a str,
    pub(super) schema: &'a CollectionSchema,
    /// For a write that has subqueries, which only the joined path runs.
    pub(super) joined: Option<(
        &'a super::dml_joined::ExecutionScope<'a>,
        &'a Subqueries<'a>,
    )>,
    pub(super) array_targets: &'a [crate::sql::ast::UpdateTarget],
}

/// `assignments` with the names that rows of `schema` store columns under.
pub(super) fn stored_assignments(
    schema: &CollectionSchema,
    assignments: &[(String, Expr)],
) -> Vec<(String, Expr)> {
    let declares_id = schema.declares_id();
    let mut assignments = assignments.to_vec();
    for (_, value) in &mut assignments {
        crate::planner::logical::rewrite_expr_for_schema(value, declares_id);
    }
    assignments
}

pub(super) fn updated_payload_from_row(
    target: &AssignmentTarget<'_>,
    row: &BatchRow,
    assignments: &[(String, Expr)],
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    current_payload: &serde_json::Value,
) -> Result<serde_json::Value, QueryError> {
    let schema = target.schema;
    let mut payload = current_payload
        .as_object()
        .cloned()
        .ok_or_else(|| QueryError::General("stored row payload must be object".to_string()))?;
    for (assignment_index, (field, expr)) in assignments.iter().enumerate() {
        if expr.is_default_assignment() {
            match target
                .cassie
                .column_default_json(target.table, field, session)
                .map_err(QueryError::from)?
            {
                Some(value) => payload.insert(field.clone(), value),
                None => payload.remove(field),
            };
            continue;
        }
        let value = match target.joined {
            Some((scope, subqueries))
                if super::dml_table_routines::runs_subqueries(expr, user_functions) =>
            {
                super::dml_subqueries::evaluate_joined(scope, subqueries, row, expr)?
            }
            _ => {
                filter::evaluate_expr_value(row, expr, params, None, user_functions, session, None)?
            }
        };
        if let Some(array_target) = target
            .array_targets
            .iter()
            .find(|target| target.assignment_index == assignment_index)
        {
            apply_array_update_value(
                &mut payload,
                field,
                &array_target.subscripts,
                &value,
                matches!(expr, Expr::StringLiteral(_)),
                (
                    &|bound: &Expr| {
                        if let Some((scope, subqueries)) = target.joined {
                            super::dml_subqueries::evaluate_joined(scope, subqueries, row, bound)
                        } else {
                            filter::evaluate_expr_value(
                                row,
                                bound,
                                params,
                                None,
                                user_functions,
                                session,
                                None,
                            )
                        }
                    },
                    session,
                ),
                schema,
            )?;
        } else {
            let value = match schema.fields.iter().find(|column| column.name == *field) {
                Some(column) if matches!(expr, Expr::StringLiteral(_)) => {
                    super::unknown_literal_value(value, &column.data_type, session)?
                }
                _ => value,
            };
            apply_update_value(&mut payload, field, &value, schema, session)?;
        }
    }
    Ok(serde_json::Value::Object(payload))
}

fn map_array_error(error: ArrayAssignmentError) -> QueryError {
    match error {
        ArrayAssignmentError::General(message) => QueryError::General(message),
        ArrayAssignmentError::TypeInput(error) => {
            QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error))
        }
        ArrayAssignmentError::SourceArrayTooSmall => QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("2202E", "source array too small").into(),
        ),
    }
}

fn apply_array_update_value(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    subscripts: &[crate::sql::ast::ArraySubscript],
    assigned: &Value,
    assigned_unknown_literal: bool,
    evaluation: (
        &impl Fn(&Expr) -> Result<Value, QueryError>,
        Option<&CassieSession>,
    ),
    schema: &CollectionSchema,
) -> Result<(), QueryError> {
    let (evaluate, session) = evaluation;
    let field_schema = schema
        .fields
        .iter()
        .find(|candidate| candidate.name == field)
        .ok_or_else(|| QueryError::General(format!("array UPDATE column '{field}' is missing")))?;
    if field_schema.data_type == crate::types::DataType::Jsonb {
        return apply_jsonb_update_value(payload, field, subscripts, assigned, evaluation);
    }
    let crate::types::DataType::Array(element_type) = &field_schema.data_type else {
        return Err(QueryError::General(format!(
            "array UPDATE target '{field}' is not an array"
        )));
    };
    if subscripts.len() != 1 {
        return Err(QueryError::General(
            "array UPDATE element and slice assignment currently requires one dimension".into(),
        ));
    }
    let element_is_json = array_assignment::element_is_json(element_type);
    let mut array = array_assignment::stored_array(payload.get(field), element_is_json)
        .map_err(map_array_error)?;
    match &subscripts[0] {
        crate::sql::ast::ArraySubscript::Index(expression) => {
            let index = array_index(&evaluate(expression)?)?;
            let assigned = if assigned_unknown_literal {
                super::unknown_literal_value(assigned.clone(), element_type, session)?
            } else {
                assigned.clone()
            };
            // The array does not keep the type of a date or time, so the value
            // is converted before it goes in.
            let assigned = match session.and_then(CassieSession::binding_temporal_session) {
                Some(temporal) => {
                    crate::executor::filter::temporal::assign(&assigned, element_type, &temporal)
                        .transpose()?
                        .unwrap_or(assigned)
                }
                None => assigned,
            };
            array_assignment::set_array_element(&mut array, index, assigned)
                .map_err(map_array_error)?;
        }
        crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
            let default_lower = array
                .dimensions()
                .first()
                .map_or(1, |dimension| dimension.lower_bound);
            let default_upper = match array.dimensions().first() {
                Some(dimension) => crate::types::array_bounds::checked_upper_bound(
                    dimension.lower_bound,
                    dimension.length,
                )
                .ok_or_else(|| QueryError::General("array upper bound exceeds INT4".into()))?,
                None => 0,
            };
            let lower = lower
                .as_ref()
                .map(|expression| array_index(&evaluate(expression)?))
                .transpose()?
                .unwrap_or(default_lower);
            let upper = upper
                .as_ref()
                .map(|expression| array_index(&evaluate(expression)?))
                .transpose()?
                .unwrap_or(default_upper);
            let assigned = if assigned_unknown_literal {
                super::unknown_literal_value(assigned.clone(), &field_schema.data_type, session)?
            } else {
                assigned.clone()
            };
            let replacement = array_assignment::slice_replacement(&assigned, element_is_json)
                .map_err(map_array_error)?;
            array_assignment::set_array_slice(&mut array, lower, upper, &replacement)
                .map_err(map_array_error)?;
        }
    }
    let array = super::converted_elements(field, &array, &field_schema.data_type, session)?
        .unwrap_or(array);
    payload.insert(field.to_string(), array.to_storage_json());
    Ok(())
}

fn apply_jsonb_update_value(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    subscripts: &[crate::sql::ast::ArraySubscript],
    assigned: &Value,
    evaluation: (
        &impl Fn(&Expr) -> Result<Value, QueryError>,
        Option<&CassieSession>,
    ),
) -> Result<(), QueryError> {
    let (evaluate, session) = evaluation;
    let mut document = payload
        .get(field)
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let value =
        super::value_to_json_for_field(field, assigned, &crate::types::DataType::Jsonb, session)?;
    let mut path = Vec::with_capacity(subscripts.len());
    for subscript in subscripts {
        let crate::sql::ast::ArraySubscript::Index(index) = subscript else {
            return Err(QueryError::General(
                "JSONB subscripting does not support slices".into(),
            ));
        };
        let index = evaluate(index)?;
        match index {
            Value::String(key) => path.push(JsonbSubscript::Key(key)),
            Value::Int64(index) => {
                path.push(JsonbSubscript::Index(index));
            }
            Value::Null => return Ok(()),
            _ => {
                return Err(QueryError::General(
                    "JSONB subscript must be a text or integer value".into(),
                ))
            }
        }
    }
    let Some((last, parents)) = path.split_last() else {
        return Ok(());
    };
    let mut target = &mut document;
    for subscript in parents {
        target = match (target, subscript) {
            (serde_json::Value::Object(object), JsonbSubscript::Key(key)) => {
                object.entry(key.clone()).or_insert(serde_json::Value::Null)
            }
            (serde_json::Value::Array(values), JsonbSubscript::Index(index)) => {
                let index = jsonb_array_index(values.len(), *index).ok_or_else(|| {
                    QueryError::General("JSONB array subscript out of range".into())
                })?;
                values.get_mut(index).ok_or_else(|| {
                    QueryError::General("JSONB array subscript out of range".into())
                })?
            }
            _ => {
                return Err(QueryError::General(
                    "JSONB path does not name a parent container".into(),
                ))
            }
        };
    }
    match (target, last) {
        (serde_json::Value::Object(object), JsonbSubscript::Key(key)) => {
            object.insert(key.clone(), value);
        }
        (serde_json::Value::Array(values), JsonbSubscript::Index(index)) => {
            let index = jsonb_array_index(values.len(), *index)
                .ok_or_else(|| QueryError::General("JSONB array subscript out of range".into()))?;
            let target = values
                .get_mut(index)
                .ok_or_else(|| QueryError::General("JSONB array subscript out of range".into()))?;
            *target = value;
        }
        _ => {
            return Err(QueryError::General(
                "JSONB subscript target is invalid".into(),
            ))
        }
    }
    payload.insert(field.to_owned(), document);
    Ok(())
}

enum JsonbSubscript {
    Key(String),
    Index(i64),
}

fn jsonb_array_index(length: usize, index: i64) -> Option<usize> {
    if index >= 0 {
        usize::try_from(index).ok().filter(|index| *index < length)
    } else {
        let distance = index
            .checked_neg()
            .and_then(|index| usize::try_from(index).ok())?;
        length.checked_sub(distance)
    }
}

pub(super) fn evaluate_array_bound(
    expression: &Expr,
    row: &BatchRow,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<i32, QueryError> {
    let value =
        filter::evaluate_expr_value(row, expression, params, None, user_functions, session, None)?;
    array_index(&value)
}

fn array_index(value: &Value) -> Result<i32, QueryError> {
    let index = value
        .as_i64()
        .and_then(|index| i32::try_from(index).ok())
        .ok_or_else(|| QueryError::General("array subscript must be an INT4 value".into()))?;
    Ok(index)
}

/// Stores a prepared row with `write` and answers `RETURNING` for it.
fn apply_update_row(
    context: &PrepareUpdateContext<'_>,
    prepared: PreparedUpdateRow,
    returning: &mut ReturningRows<'_>,
    write: impl FnOnce(
        &str,
        &serde_json::Value,
        serde_json::Value,
    ) -> Result<cassie_storage::adapter::DocumentRef, QueryError>,
) -> Result<(), QueryError> {
    check_timeout(context.controls)?;
    let document = write(&prepared.row_id, &prepared.before_payload, prepared.payload)?;
    if returning.is_wanted() {
        returning.push(inserted_row_to_batch_row(
            &prepared.row_id,
            context.schema,
            &document.payload,
        ))?;
    }
    Ok(())
}
