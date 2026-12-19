use std::collections::BTreeSet;

use super::dml_row_claims::{claim_with_wait, AdmittedJoin, RowMutation, RowWaitContext};
use super::{
    apply_update_value, build_dml_result, check_timeout, dml_referential_actions, filter,
    inserted_row_to_batch_row, row_id_from_batch_row, BatchRow, Cassie, CassieSession,
    CollectionSchema, DmlResultContext, Expr, FunctionMeta, HashMap, QueryError,
    QueryExecutionControls, Value,
};
use cassie_runtime::QueryResult;

#[cfg(test)]
#[path = "dml_update_admission_tests.rs"]
mod admission_tests;

/// Initial target identities owned by this explicit READ COMMITTED statement.
pub(in crate::executor::execution) struct AdmittedUpdateRows {
    pub(super) ids: BTreeSet<String>,
    pub(super) join: Option<super::dml_row_claims::AdmittedJoin>,
    pub(super) expression_read: Option<std::sync::Arc<crate::app::StatementDataRead>>,
    _target_memory: Option<crate::runtime::QueryMemoryReservation>,
    /// Temporary claim of an autocommit statement, released when the statement ends.
    claim: Option<super::dml_row_claims::RowClaim>,
}

struct PreparedUpdateRow {
    row_id: String,
    before_payload: serde_json::Value,
    payload: serde_json::Value,
}

struct PrepareUpdateContext<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    statement: &'a crate::sql::ast::UpdateStatement,
    params: &'a [Value],
    user_functions: &'a HashMap<String, FunctionMeta>,
    schema: &'a CollectionSchema,
    controls: &'a QueryExecutionControls,
    subqueries: &'a super::dml_subqueries::RowSubqueries<'a>,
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
    if super::dml_joined_update::update_is_joined(statement) {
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
    let returning_read_controls = if expression_needs_snapshot(statement) {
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
        admitted.map(|rows| &rows.ids),
    )?;
    let mut folded = statement.clone();
    for (_, expr) in &mut folded.assignments {
        *expr = subqueries.fold(expr)?;
    }

    let statement = &folded;
    let mut returning_rows = Vec::new();
    let prepare_context = PrepareUpdateContext {
        cassie,
        session,
        statement,
        params,
        user_functions,
        schema: &schema,
        controls,
        subqueries: &subqueries,
    };
    let mut prepared_rows = Vec::with_capacity(matched_rows.len());
    for row in &matched_rows {
        check_timeout(controls)?;
        prepared_rows.push(prepare_update_row(&prepare_context, row)?);
    }
    for prepared in prepared_rows {
        apply_update_row(
            cassie,
            session,
            statement,
            &schema,
            prepared,
            &mut returning_rows,
            controls,
        )?;
    }
    let updated_count = if statement.returning.is_empty() {
        matched_rows.len()
    } else {
        returning_rows.len()
    };
    build_dml_result(
        &DmlResultContext {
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
        },
        updated_count,
        returning_rows,
    )
}

fn update_schema(cassie: &Cassie, table: &str) -> Result<CollectionSchema, QueryError> {
    cassie
        .catalog
        .get_schema(table)
        .ok_or_else(|| QueryError::General(format!("collection '{table}' not found")))
}

fn expression_needs_snapshot(statement: &crate::sql::ast::UpdateStatement) -> bool {
    !statement.row_subqueries.is_empty()
        || super::super::exists_projection::contains(&statement.returning)
        || statement
            .assignments
            .iter()
            .map(|(_, expr)| expr)
            .chain(&statement.filter)
            .any(Expr::contains_subquery)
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

/// Admit explicit READ COMMITTED UPDATE row ownership before the DML gate.
/// After a wait only the initially selected rows may be rechecked and updated.
pub(in crate::executor::execution) fn admit_read_committed_update_rows(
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
    if session.is_repeatable_read_write() {
        return Ok(None);
    }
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
    let expression_controls = expression_needs_snapshot(statement)
        .then(|| {
            crate::executor::execution::entrypoints::statement_read_controls(
                cassie,
                Some(session),
                controls,
            )
        })
        .transpose()?;
    let controls = expression_controls.as_ref().unwrap_or(controls);
    let (ids, join) =
        initial_update_targets(cassie, session, statement, params, user_functions, controls)?;
    let target_memory = join
        .as_ref()
        .map(|_| super::dml_row_claims::reserve_target_ids(&ids, controls))
        .transpose()?;
    let mut initial = AdmittedUpdateRows {
        claim: None,
        ids,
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
) -> Result<(BTreeSet<String>, Option<AdmittedJoin>), QueryError> {
    let (ids, join) = if super::dml_joined_update::update_is_joined(statement) {
        let join = super::dml_joined_update::initial_update_join(
            cassie,
            session,
            statement,
            params,
            user_functions,
            controls,
        )?;
        (join.admitted_ids(false), Some(join))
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
        (ids, None)
    };
    Ok((ids, join))
}

pub(super) fn matched_dml_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    filter_expr: Option<&Expr>,
    subqueries: &super::dml_subqueries::RowSubqueries<'_>,
    controls: &QueryExecutionControls,
    admitted: Option<&BTreeSet<String>>,
) -> Result<Vec<BatchRow>, QueryError> {
    let request = super::dml_keyed_rows::DmlRowRequest {
        cassie,
        session,
        table,
        filter: filter_expr,
        params: subqueries.params,
    };
    if let Some(ids) = admitted {
        let rows = super::dml_keyed_rows::current_target_rows(&request, ids, controls)?;
        return if let Some(filter_expr) = filter_expr {
            subqueries.filter(rows, filter_expr)
        } else {
            Ok(rows)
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
            subqueries: Some(context.subqueries),
            joined_scope: None,
            array_targets: &context.statement.array_targets,
        },
        row,
        &context.statement.assignments,
        context.params,
        context.user_functions,
        context.session,
        &current.payload,
    )?;
    let mut payload = payload;
    context.cassie.discard_stale_vector_embeddings(
        &context.statement.table,
        &mut payload,
        context
            .statement
            .assignments
            .iter()
            .map(|(field, _)| field.as_str()),
    );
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
    pub(super) subqueries: Option<&'a super::dml_subqueries::RowSubqueries<'a>>,
    pub(super) joined_scope: Option<&'a super::dml_joined::ExecutionScope<'a>>,
    pub(super) array_targets: &'a [crate::sql::ast::UpdateTarget],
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
    let schema_has_id = schema.declares_id();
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
        let mut expr = expr.clone();
        crate::planner::logical::rewrite_expr_for_schema(&mut expr, schema_has_id);
        let value = match (target.subqueries, target.joined_scope) {
            (Some(subqueries), _) if expr.contains_subquery() => subqueries.evaluate(row, &expr)?,
            (_, Some(scope)) if expr.contains_subquery() => {
                super::dml_subqueries::evaluate_joined(scope, row, &expr)?
            }
            _ => filter::evaluate_expr_value(
                row,
                &expr,
                params,
                None,
                user_functions,
                session,
                None,
            )?,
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
                (row, params, user_functions, session),
                schema,
            )?;
        } else {
            let value = match schema.fields.iter().find(|column| column.name == *field) {
                Some(column) if matches!(expr, Expr::StringLiteral(_)) => {
                    super::unknown_literal_value(value, &column.data_type)?
                }
                _ => value,
            };
            apply_update_value(&mut payload, field, &value, schema)?;
        }
    }
    Ok(serde_json::Value::Object(payload))
}

fn apply_array_update_value(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    subscripts: &[crate::sql::ast::ArraySubscript],
    assigned: &Value,
    assigned_unknown_literal: bool,
    evaluation: (
        &BatchRow,
        &[Value],
        &HashMap<String, FunctionMeta>,
        Option<&CassieSession>,
    ),
    schema: &CollectionSchema,
) -> Result<(), QueryError> {
    let (row, params, user_functions, session) = evaluation;
    let field_schema = schema
        .fields
        .iter()
        .find(|candidate| candidate.name == field)
        .ok_or_else(|| QueryError::General(format!("array UPDATE column '{field}' is missing")))?;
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
    let mut array = match payload.get(field) {
        Some(value) if value.is_null() => crate::types::SqlArray::empty(),
        Some(value)
            if value
                .as_object()
                .is_some_and(|object| object.contains_key("$cassie_array_v1")) =>
        {
            crate::types::SqlArray::from_storage_json(value).map_err(QueryError::General)?
        }
        Some(value) => crate::types::SqlArray::from_nested_json(
            value,
            matches!(
                element_type.as_ref(),
                crate::types::DataType::Json | crate::types::DataType::Jsonb
            ),
        )
        .map_err(QueryError::General)?,
        None => crate::types::SqlArray::empty(),
    };
    match &subscripts[0] {
        crate::sql::ast::ArraySubscript::Index(expression) => {
            let index = evaluate_array_bound(expression, row, params, user_functions, session)?;
            let assigned = if assigned_unknown_literal {
                super::unknown_literal_value(assigned.clone(), element_type)?
            } else {
                assigned.clone()
            };
            set_array_element(&mut array, index, assigned)?;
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
                .map(|expression| {
                    evaluate_array_bound(expression, row, params, user_functions, session)
                })
                .transpose()?
                .unwrap_or(default_lower);
            let upper = upper
                .as_ref()
                .map(|expression| {
                    evaluate_array_bound(expression, row, params, user_functions, session)
                })
                .transpose()?
                .unwrap_or(default_upper);
            let assigned = if assigned_unknown_literal {
                super::unknown_literal_value(assigned.clone(), &field_schema.data_type)?
            } else {
                assigned.clone()
            };
            let replacement = match &assigned {
                Value::Array(array) => array.clone(),
                Value::Json(value) if value.is_array() => crate::types::SqlArray::from_nested_json(
                    value,
                    matches!(
                        element_type.as_ref(),
                        crate::types::DataType::Json | crate::types::DataType::Jsonb
                    ),
                )
                .map_err(QueryError::General)?,
                _ => {
                    return Err(QueryError::General(
                        "array slice assignment requires an array value".into(),
                    ));
                }
            };
            set_array_slice(&mut array, lower, upper, &replacement)?;
        }
    }
    payload.insert(field.to_string(), array.to_storage_json());
    Ok(())
}

fn evaluate_array_bound(
    expression: &Expr,
    row: &BatchRow,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<i32, QueryError> {
    let value =
        filter::evaluate_expr_value(row, expression, params, None, user_functions, session, None)?;
    let index = value
        .as_i64()
        .and_then(|index| i32::try_from(index).ok())
        .ok_or_else(|| QueryError::General("array subscript must be an INT4 value".into()))?;
    Ok(index)
}

fn set_array_element(
    array: &mut crate::types::SqlArray,
    index: i32,
    value: Value,
) -> Result<(), QueryError> {
    if array.dimensions().is_empty() {
        *array = crate::types::SqlArray::new(
            vec![crate::types::ArrayDimension {
                length: 1,
                lower_bound: index,
            }],
            vec![value],
        )
        .map_err(QueryError::General)?;
        return Ok(());
    }
    if array.dimensions().len() != 1 {
        return Err(QueryError::General(
            "array element assignment requires a one-dimensional array".into(),
        ));
    }
    let dimension = array.dimensions()[0];
    let upper_bound = dimension
        .lower_bound
        .checked_add(dimension.length - 1)
        .ok_or_else(|| QueryError::General("array upper bound exceeds INT4".into()))?;
    check_grown_bounds(dimension.lower_bound.min(index), upper_bound.max(index))?;
    let mut elements = array.elements().to_vec();
    let mut lower_bound = dimension.lower_bound;
    if index < lower_bound {
        let prefix = usize::try_from(
            lower_bound
                .checked_sub(index)
                .ok_or_else(|| QueryError::General("array subscript is out of range".into()))?,
        )
        .map_err(|_| QueryError::General("array dimension exceeds INT4".into()))?;
        let mut expanded = Vec::new();
        expanded
            .try_reserve(prefix.saturating_add(elements.len()))
            .map_err(|error| QueryError::General(format!("cannot expand array: {error}")))?;
        expanded.resize(prefix, Value::Null);
        expanded.append(&mut elements);
        elements = expanded;
        lower_bound = index;
    }
    let relative_index = index
        .checked_sub(lower_bound)
        .ok_or_else(|| QueryError::General("array subscript is out of range".into()))?;
    let position = usize::try_from(relative_index)
        .map_err(|_| QueryError::General("array subscript is out of range".into()))?;
    if index > upper_bound {
        let new_length = usize::try_from(
            index
                .checked_sub(lower_bound)
                .and_then(|relative| relative.checked_add(1))
                .ok_or_else(|| QueryError::General("array dimension exceeds INT4".into()))?,
        )
        .map_err(|_| QueryError::General("array dimension exceeds INT4".into()))?;
        elements
            .try_reserve(new_length.saturating_sub(elements.len()))
            .map_err(|error| QueryError::General(format!("cannot expand array: {error}")))?;
        elements.resize(new_length, Value::Null);
    }
    elements[position] = value;
    *array = crate::types::SqlArray::new(
        vec![crate::types::ArrayDimension {
            length: i32::try_from(elements.len())
                .map_err(|_| QueryError::General("array dimension exceeds INT4".into()))?,
            lower_bound,
        }],
        elements,
    )
    .map_err(QueryError::General)?;
    Ok(())
}

/// Reject an assignment whose resulting dimension PostgreSQL would refuse (54000).
fn check_grown_bounds(lower: i32, upper: i32) -> Result<(), QueryError> {
    crate::types::array_bounds::check_dimension_bounds(
        lower,
        i64::from(upper) - i64::from(lower) + 1,
    )
    .map_err(|error| QueryError::Cassie(crate::app::CassieError::TypeInput(error)))
}

fn set_array_slice(
    array: &mut crate::types::SqlArray,
    lower: i32,
    upper: i32,
    replacement: &crate::types::SqlArray,
) -> Result<(), QueryError> {
    if replacement.dimensions().len() > 1 {
        return Err(QueryError::General(
            "array slice replacement must be one-dimensional".into(),
        ));
    }
    if upper < lower {
        return Ok(());
    }
    let target_length = validate_slice_length(lower, upper, array.is_empty(), replacement.len())?;
    let (mut old_lower, mut old_length, mut elements) = if array.is_empty() {
        (1, 0_usize, Vec::new())
    } else {
        if array.dimensions().len() != 1 {
            return Err(QueryError::General(
                "array slice assignment requires a one-dimensional array".into(),
            ));
        }
        (
            array.dimensions()[0].lower_bound,
            usize::try_from(array.dimensions()[0].length)
                .map_err(|_| QueryError::General("array dimension out of range".into()))?,
            array.elements().to_vec(),
        )
    };
    if lower < old_lower {
        let prefix =
            usize::try_from(old_lower.checked_sub(lower).ok_or_else(|| {
                QueryError::General("array slice lower bound out of range".into())
            })?)
            .map_err(|_| QueryError::General("array slice lower bound out of range".into()))?;
        let mut expanded = Vec::new();
        expanded
            .try_reserve(prefix.saturating_add(elements.len()))
            .map_err(|error| QueryError::General(format!("cannot expand array slice: {error}")))?;
        expanded.resize(prefix, Value::Null);
        expanded.append(&mut elements);
        elements = expanded;
        old_length = old_length
            .checked_add(prefix)
            .ok_or_else(|| QueryError::General("array dimension exceeds INT4".into()))?;
        old_lower = lower;
    }
    let old_upper = old_lower
        .checked_add(
            i32::try_from(old_length)
                .map_err(|_| QueryError::General("array dimension exceeds INT4".into()))?,
        )
        .and_then(|exclusive| exclusive.checked_sub(1))
        .ok_or_else(|| QueryError::General("array upper bound exceeds INT4".into()))?;
    check_grown_bounds(old_lower, old_upper.max(upper))?;
    if upper > old_upper {
        let extra =
            usize::try_from(upper.checked_sub(old_upper).ok_or_else(|| {
                QueryError::General("array slice upper bound out of range".into())
            })?)
            .map_err(|_| QueryError::General("array slice upper bound out of range".into()))?;
        elements
            .try_reserve(extra)
            .map_err(|error| QueryError::General(format!("cannot expand array slice: {error}")))?;
        let new_length = elements
            .len()
            .checked_add(extra)
            .ok_or_else(|| QueryError::General("array dimension exceeds INT4".into()))?;
        elements.resize(new_length, Value::Null);
    }
    let start = usize::try_from(
        lower
            .checked_sub(old_lower)
            .ok_or_else(|| QueryError::General("array slice lower bound out of range".into()))?,
    )
    .map_err(|_| QueryError::General("array slice lower bound out of range".into()))?;
    let end = usize::try_from(
        upper
            .checked_sub(old_lower)
            .and_then(|relative| relative.checked_add(1))
            .ok_or_else(|| QueryError::General("array slice upper bound out of range".into()))?,
    )
    .map_err(|_| QueryError::General("array slice upper bound out of range".into()))?;
    elements[start..end].clone_from_slice(&replacement.elements()[..target_length]);
    *array = crate::types::SqlArray::new(
        vec![crate::types::ArrayDimension {
            length: i32::try_from(elements.len())
                .map_err(|_| QueryError::General("array dimension exceeds INT4".into()))?,
            lower_bound: old_lower,
        }],
        elements,
    )
    .map_err(QueryError::General)?;
    Ok(())
}

fn validate_slice_length(
    lower: i32,
    upper: i32,
    target_is_empty: bool,
    replacement_length: usize,
) -> Result<usize, QueryError> {
    let target_length = upper
        .checked_sub(lower)
        .and_then(|length| length.checked_add(1))
        .and_then(|length| usize::try_from(length).ok())
        .ok_or_else(|| QueryError::General("array slice length is out of range".into()))?;
    if target_is_empty && replacement_length != target_length {
        return Err(QueryError::General(
            "array slice assignment dimensions do not match".into(),
        ));
    }
    if replacement_length < target_length {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("2202E", "source array too small").into(),
        ));
    }
    Ok(target_length)
}

fn apply_update_row(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::UpdateStatement,
    schema: &CollectionSchema,
    prepared: PreparedUpdateRow,
    returning_rows: &mut Vec<BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    check_timeout(controls)?;
    let row_id = prepared.row_id.clone();
    let document = dml_referential_actions::update_existing_row(
        cassie,
        session,
        &statement.table,
        &prepared.row_id,
        &prepared.before_payload,
        prepared.payload,
        controls,
    )?;
    if !statement.returning.is_empty() {
        returning_rows.push(inserted_row_to_batch_row(
            &row_id,
            schema,
            &document.payload,
        ));
    }
    Ok(())
}
