#[path = "insert_wait_inputs.rs"]
mod wait_inputs;
use super::dml_assigned_casts::AssignedCasts;
use super::dml_returning;
use super::{
    apply_update_value, check_timeout, dml_referential_actions, execute_plan, filter,
    inserted_row_to_batch_row, integral_json_number, json_to_value, stored_field_value,
    value_to_json_for_field, BatchRow, Cassie, CassieSession, CollectionSchema, CteContext,
    DataType, DmlResultContext, Expr, FieldMeta, FunctionMeta, HashMap, InsertSource, LogicalPlan,
    QueryError, QuerySource, ReturningRows, Value,
};
use cassie_mutations::InsertValue;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
pub(in crate::executor::execution) use wait_inputs::{
    execute_prepared_insert, prepare_waiting_insert, WaitingInsert,
};

#[path = "insert_cells.rs"]
mod cells;
#[path = "dml_insert_conflict.rs"]
mod conflict;
#[path = "dml_insert_conflict_intents.rs"]
mod conflict_intents;
#[path = "dml_insert_conflict_update.rs"]
mod conflict_update;
#[path = "insert_source_owner.rs"]
mod source_owner;
pub(crate) use conflict_intents::{
    repeatable_conflict_failure, resolve_transaction_conflict_intents,
};
#[path = "insert_values.rs"]
mod scalar_values;

use conflict::find_insert_conflict_row_id;
use conflict_update::{reject_second_conflict_update, resolve_autocommit_insert_conflict};

pub(in crate::executor::execution) fn execute_insert(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    super::dml_table_routines::check_insert(&cassie.catalog, user_functions, statement)?;
    let (has_exists_returning, returning_read_controls) = prepare_insert_returning_read_controls(
        cassie,
        session,
        (&statement.returning, user_functions),
        controls,
    )?;
    let statement_read_controls = returning_read_controls.as_ref().unwrap_or(controls);
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", statement.table))
    })?;
    let (target_fields, mut source_rows) = prepare_insert_source_rows(
        cassie,
        session,
        statement,
        params,
        user_functions,
        &schema,
        statement_read_controls,
    )?;

    let rows = source_rows.take_rows();
    let _sequence_blocks = cells::reserve_sequence_values(&rows);
    let payloads = cells::payloads(cassie, session, &statement.table, &target_fields, rows);
    execute_insert_payloads(
        cassie,
        session,
        statement,
        params,
        user_functions,
        controls,
        InsertPayloads {
            claim_row: None,
            schema,
            has_exists_returning,
            statement_view: returning_read_controls,
            payloads,
        },
    )
}

/// Controls pinned to the data as it was before the statement's first write,
/// when a `DO UPDATE` expression contains a subquery that must read it.
fn conflict_update_snapshot_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    (statement, user_functions): (
        &crate::sql::ast::InsertStatement,
        &HashMap<String, FunctionMeta>,
    ),
    controls: &QueryExecutionControls,
) -> Result<Option<QueryExecutionControls>, QueryError> {
    let Some(clause) = statement.on_conflict.as_ref() else {
        return Ok(None);
    };
    let crate::sql::ast::InsertConflictAction::DoUpdate {
        assignments,
        filter,
    } = &clause.action
    else {
        return Ok(None);
    };
    let reads_data = !clause.update_row_subqueries.is_empty()
        || assignments
            .iter()
            .map(|(_, value)| value)
            .chain(filter)
            .any(|expr| super::dml_table_routines::runs_subqueries(expr, user_functions));
    if !reads_data {
        return Ok(None);
    }
    crate::executor::execution::entrypoints::statement_read_controls(cassie, session, controls)
        .map(Some)
}

/// Makes the statement the owner of an existing row before it reads that row.
pub(in crate::executor::execution) type ClaimRow<'a> = &'a dyn Fn(&str) -> Result<(), QueryError>;

struct InsertPayloads<'a, I> {
    claim_row: Option<ClaimRow<'a>>,
    schema: CollectionSchema,
    has_exists_returning: bool,
    /// What the subqueries of `RETURNING` and `DO UPDATE` read.
    statement_view: Option<QueryExecutionControls>,
    payloads: I,
}

fn execute_insert_payloads(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    inputs: InsertPayloads<'_, impl Iterator<Item = Result<serde_json::Value, QueryError>>>,
) -> Result<QueryResult, QueryError> {
    let InsertPayloads {
        claim_row,
        schema,
        has_exists_returning,
        statement_view,
        payloads,
    } = inputs;
    let statement_read_controls = statement_view.as_ref().unwrap_or(controls);
    let mut affected_count = 0usize;
    let conflict_images = std::cell::RefCell::new(HashMap::new());
    let insert_context = InsertExecutionContext {
        cassie,
        session,
        statement,
        params,
        user_functions,
        schema: &schema,
        controls,
        expression_controls: statement_read_controls,
        apply_defaults: false,
        conflict_images: statement
            .returning_aliases
            .is_some()
            .then_some(&conflict_images),
        conflict_source: std::cell::OnceCell::new(),
        claim_row,
        run_once: RunOnce::default(),
    };
    let returning_schema = row_image_schema(statement, &schema);
    let result_context = DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "INSERT 0",
        controls,
        statement_read_controls,
        returning_schema: returning_schema.as_ref(),
    };
    let projection_schema = has_exists_returning
        .then(|| dml_returning::prepare_projection_schema(&result_context))
        .transpose()?;
    let mut projected_returning_rows = projection_schema
        .as_ref()
        .map(|_| cassie_runtime::accounted::AccountedVec::try_new(controls))
        .transpose()?;
    let mut returning = ReturningRows::new(result_context)?;
    let mut affected_row_ids = std::collections::HashSet::new();
    for payload in payloads {
        check_timeout(controls)?;
        let Some(row_id) = execute_insert_payload(&insert_context, &payload?, &affected_row_ids)?
        else {
            continue;
        };
        affected_row_ids.insert(row_id.clone());
        affected_count += 1;
        let Some(row) = insert_returning_row(&insert_context, &row_id)? else {
            continue;
        };
        if let (Some(projection_schema), Some(projected_rows)) =
            (&projection_schema, &mut projected_returning_rows)
        {
            for row in dml_returning::project(&result_context, projection_schema, vec![row])? {
                projected_rows.try_push_with(0, || row)?;
            }
        } else {
            returning.push(row)?;
        }
    }
    if let (Some(projection_schema), Some(projected_rows)) =
        (&projection_schema, projected_returning_rows)
    {
        let (rows, _rows_memory) = projected_rows.into_parts();
        dml_returning::finish_projected(&result_context, projection_schema, affected_count, rows)
    } else {
        returning.finish(affected_count)
    }
}

fn prepare_insert_returning_read_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    (returning, user_functions): (
        &[crate::sql::ast::SelectItem],
        &HashMap<String, FunctionMeta>,
    ),
    controls: &QueryExecutionControls,
) -> Result<(bool, Option<QueryExecutionControls>), QueryError> {
    let has_exists_returning =
        crate::executor::execution::exists_projection::contains_routine_subquery(
            returning,
            user_functions,
        );
    let returning_read_controls = if has_exists_returning {
        Some(
            crate::executor::execution::entrypoints::statement_read_controls(
                cassie, session, controls,
            )?,
        )
    } else {
        None
    };
    Ok((has_exists_returning, returning_read_controls))
}

fn prepare_insert_source_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<(Vec<FieldMeta>, source_owner::OwnedInsertSource), QueryError> {
    let mut source_rows =
        insert_source_rows(cassie, session, statement, params, user_functions, controls)?;
    let source_width = source_rows.rows().first().map_or_else(
        || cassie_mutations::insert_source::insert_source_width(statement, schema),
        Vec::len,
    );
    if short_star_is_unclear(cassie, statement, schema, source_width) {
        return Err(QueryError::General(format!(
            "INSERT column/value counts mismatch: {} columns, {source_width} values",
            schema.fields.len()
        )));
    }
    let target_fields = insert_target_fields(statement, schema, source_width)?;
    cassie_mutations::insert_source::validate_insert_source_rows(
        source_rows.rows(),
        target_fields.len(),
    )
    .map_err(QueryError::General)?;
    let array_memory = materialize_insert_array_targets(
        statement,
        source_rows.rows_mut(),
        &target_fields,
        params,
        user_functions,
        session,
        controls,
    )?;
    source_rows.absorb_memory(array_memory);
    let (target_fields, rows) = super::identity_insert::apply_identity_policy(
        cassie,
        statement,
        target_fields,
        source_rows.take_rows(),
        |cell| matches!(cell, InsertValue::Default),
    )?;
    source_rows.replace_rows(rows);
    Ok((target_fields, source_rows))
}

/// Inserts one already-evaluated row, as `MERGE ... THEN INSERT` does, and
/// returns its stored row id.
pub(super) fn insert_evaluated_row(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    row: Vec<Value>,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<String, QueryError> {
    check_timeout(controls)?;
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", statement.table))
    })?;
    let target_fields = insert_target_fields(statement, &schema, row.len())?;
    let mut row = vec![row];
    let _array_memory = materialize_insert_array_target_values(
        statement,
        row.first_mut().expect("one INSERT row"),
        &target_fields,
        params,
        user_functions,
        session,
        controls,
    )?;
    let row = row.into_iter().next().expect("one INSERT row");
    let (target_fields, rows) = super::identity_insert::apply_identity_policy(
        cassie,
        statement,
        target_fields,
        vec![row],
        |_| false,
    )?;
    let context = InsertExecutionContext {
        cassie,
        session,
        statement,
        params,
        user_functions,
        schema: &schema,
        controls,
        expression_controls: controls,
        apply_defaults: true,
        conflict_images: None,
        conflict_source: std::cell::OnceCell::new(),
        claim_row: None,
        run_once: RunOnce::default(),
    };
    let row = rows.into_iter().next().unwrap_or_default();
    execute_insert_source_row(
        &context,
        &target_fields,
        &row,
        &std::collections::HashSet::new(),
    )?
    .ok_or_else(|| QueryError::General("INSERT stored no row".to_string()))
}

fn materialize_insert_array_targets(
    statement: &crate::sql::ast::InsertStatement,
    rows: &mut [Vec<InsertValue>],
    fields: &[FieldMeta],
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    let mut memory = controls.reserve_query_memory(0)?;
    for row in rows {
        for target in &statement.array_targets {
            let Some(cell) = row.get_mut(target.assignment_index) else {
                return Err(QueryError::General(
                    "INSERT array target has no source value".into(),
                ));
            };
            let field = fields.get(target.assignment_index).ok_or_else(|| {
                QueryError::General("INSERT array target has no destination field".into())
            })?;
            let DataType::Array(element_type) = &field.data_type else {
                return Err(QueryError::General(format!(
                    "array INSERT target '{}' is not an array",
                    field.name
                )));
            };
            let value = match std::mem::replace(cell, InsertValue::Default) {
                InsertValue::Default => {
                    return Err(QueryError::General(
                        "DEFAULT cannot name an INSERT array element".into(),
                    ));
                }
                InsertValue::Value(value) => value,
                InsertValue::UnknownLiteral(value) => {
                    super::unknown_literal_value(value, element_type, session)?
                }
            };
            *cell = InsertValue::Value(insert_array_value(
                &target.subscripts,
                value,
                params,
                user_functions,
                session,
                &mut memory,
            )?);
        }
    }
    Ok(memory)
}

fn materialize_insert_array_target_values(
    statement: &crate::sql::ast::InsertStatement,
    row: &mut [Value],
    fields: &[FieldMeta],
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    let mut memory = controls.reserve_query_memory(0)?;
    for target in &statement.array_targets {
        let Some(value) = row.get_mut(target.assignment_index) else {
            return Err(QueryError::General(
                "INSERT array target has no source value".into(),
            ));
        };
        let field = fields.get(target.assignment_index).ok_or_else(|| {
            QueryError::General("INSERT array target has no destination field".into())
        })?;
        if !matches!(field.data_type, DataType::Array(_)) {
            return Err(QueryError::General(format!(
                "array INSERT target '{}' is not an array",
                field.name
            )));
        }
        *value = insert_array_value(
            &target.subscripts,
            std::mem::replace(value, Value::Null),
            params,
            user_functions,
            session,
            &mut memory,
        )?;
    }
    Ok(memory)
}

fn insert_array_value(
    subscripts: &[crate::sql::ast::ArraySubscript],
    value: Value,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Value, QueryError> {
    let [crate::sql::ast::ArraySubscript::Index(index)] = subscripts else {
        return Err(QueryError::General(
            "array INSERT element and slice assignment currently requires one index".into(),
        ));
    };
    let empty = BatchRow::new(Vec::new());
    let index =
        super::dml_update::evaluate_array_bound(index, &empty, params, user_functions, session)?;
    if index < 1 {
        return Err(QueryError::General(
            "new array element indexes must start at one".into(),
        ));
    }
    let length = usize::try_from(index)
        .map_err(|_| QueryError::General("array subscript is out of range".into()))?;
    memory.try_grow(cassie_runtime::memory::retained::add(
        cassie_runtime::memory::retained::mul(
            cassie_runtime::memory::retained::grown_capacity(length, 4)?,
            std::mem::size_of::<Value>(),
        )?,
        cassie_runtime::memory::retained::mul(
            cassie_runtime::memory::retained::grown_capacity(1, 4)?,
            std::mem::size_of::<crate::types::ArrayDimension>(),
        )?,
    )?)?;
    let mut elements = Vec::new();
    elements
        .try_reserve_exact(length)
        .map_err(|error| QueryError::General(format!("cannot allocate array target: {error}")))?;
    elements.resize(length, Value::Null);
    elements[length - 1] = value;
    crate::types::SqlArray::from_elements(elements)
        .map(Value::Array)
        .map_err(|message| QueryError::General(message.clone()))
}

fn insert_source_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<source_owner::OwnedInsertSource, QueryError> {
    match &statement.source {
        InsertSource::Values(rows) => scalar_values::evaluate(
            rows,
            &scalar_values::ValuesContext {
                cassie,
                params,
                functions: user_functions,
                session,
                controls,
            },
        )
        .map(source_owner::OwnedInsertSource::values),
        InsertSource::Select(select) => {
            let statement_controls =
                crate::executor::execution::entrypoints::statement_read_controls(
                    cassie, session, controls,
                )?;
            let uncapped_controls = statement_controls.for_uncapped_input();
            let controls = &uncapped_controls;
            let (_read_scope, _overlay_scope) =
                crate::executor::execution::entrypoints::enter_statement_read(controls);
            let logical = LogicalPlan {
                command: None,
                source: select.source.clone(),
                collection: match &select.source {
                    QuerySource::Values { .. } => "values".into(),
                    QuerySource::Aliased { source, .. }
                    | QuerySource::TableSample { source, .. } => {
                        cassie_planner::logical::source_name(source)
                    }
                    QuerySource::Collection(name) => name.to_string(),
                    QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
                        name.clone()
                    }
                    QuerySource::Subquery { alias, .. } => alias.clone(),
                    QuerySource::SingleRow => "single_row".to_string(),
                    QuerySource::Join { .. } => "join".to_string(),
                },
                ctes: select.ctes.clone(),
                distinct: select.distinct,
                distinct_on: select.distinct_on.clone(),
                projection: select.projection.clone(),
                filter: select.filter.clone(),
                group_by: select.group_by.clone(),
                grouping_subtotal: select.grouping_subtotal,
                having: select.having.clone(),
                order: select.order.clone(),
                limit: select.limit.clone(),
                offset: select.offset.clone(),
                set: select.set.clone(),
            };
            // Constructed here, so it needs the reserved-id rewrite too —
            // otherwise `INSERT ... SELECT id` stores NULL instead of the
            // source rows' internal identity.
            let mut logical = logical;
            crate::planner::logical::rewrite_reserved_id_references(&mut logical, &cassie.catalog);
            // The planner applies this to every SELECT; a WHERE conjunct that guards a lateral
            // set-returning source must also run before the expansion here, or a row the WHERE
            // excludes still raises from the function (CREATE TABLE AS inserts through this too).
            crate::planner::lateral_filter::push_into_lateral_join(&mut logical);
            let mut cte_context = CteContext::new();
            let rows = execute_plan(
                cassie,
                session,
                &logical,
                &mut cte_context,
                user_functions,
                params,
                controls,
            )?;
            let mut source = source_owner::from_select(rows, controls)?;
            if let Some(casts) =
                AssignedCasts::new(&statement.casts, user_functions, session, controls)
            {
                casts.inserted(source.rows_mut())?;
            }
            Ok(source)
        }
    }
}

fn payload_from_insert_row(
    target_fields: &[FieldMeta],
    source_row: &[Value],
    session: Option<&CassieSession>,
) -> Result<serde_json::Map<String, serde_json::Value>, QueryError> {
    let mut payload = serde_json::Map::with_capacity(target_fields.len());
    for (field, value) in target_fields.iter().zip(source_row.iter()) {
        if matches!(field.data_type, DataType::Json | DataType::Jsonb)
            && matches!(value, Value::Null)
        {
            continue;
        }
        payload.insert(
            field.name.clone(),
            value_to_json_for_field(&field.name, value, &field.data_type, session)?,
        );
    }
    Ok(payload)
}

struct InsertExecutionContext<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    statement: &'a crate::sql::ast::InsertStatement,
    params: &'a [Value],
    user_functions: &'a HashMap<String, FunctionMeta>,
    schema: &'a CollectionSchema,
    controls: &'a QueryExecutionControls,
    /// Where the subqueries of `DO UPDATE` read. The rows that the statement
    /// writes are read with `controls`, as they are now.
    expression_controls: &'a QueryExecutionControls,
    apply_defaults: bool,
    /// Prior payloads of rows a conflict update changed, for `RETURNING OLD`.
    conflict_images: Option<&'a std::cell::RefCell<HashMap<String, serde_json::Value>>>,
    /// What the conflict intents of this statement's rows share, once one is staged.
    conflict_source: std::cell::OnceCell<std::sync::Arc<crate::app::SharedConflictSource>>,
    claim_row: Option<ClaimRow<'a>>,
    run_once: RunOnce,
}

type SharedValues = std::rc::Rc<super::dml_row_subquery::OwnedAssignmentValues>;

/// What the subqueries of `DO UPDATE` that take nothing from its rows returned:
/// each runs once for the statement.
#[derive(Default)]
struct RunOnce {
    /// Each expression with those subqueries run, by its address in the statement.
    expressions: std::cell::RefCell<HashMap<usize, Expr>>,
    /// The values of each such `SET (...) = (SELECT ...)`, by its position,
    /// and `None` for one that takes something from the rows.
    rows: std::cell::RefCell<HashMap<usize, Option<SharedValues>>>,
}

impl InsertExecutionContext<'_> {
    fn referential<'a>(
        &'a self,
        children: &'a super::dml_referential_actions::ChildRows,
    ) -> super::dml_referential_actions::ReferentialScope<'a> {
        super::dml_referential_actions::ReferentialScope {
            cassie: self.cassie,
            session: self.session,
            controls: self.controls,
            children,
        }
    }

    fn conflict_source(
        &self,
    ) -> Result<&std::sync::Arc<crate::app::SharedConflictSource>, QueryError> {
        if let Some(source) = self.conflict_source.get() {
            return Ok(source);
        }
        let source = crate::app::SharedConflictSource::new(
            self.statement,
            self.params,
            self.user_functions,
            self.schema,
            self.controls,
        )?;
        Ok(self.conflict_source.get_or_init(|| source))
    }
}

fn execute_insert_source_row(
    context: &InsertExecutionContext<'_>,
    target_fields: &[FieldMeta],
    source_row: &[Value],
    affected_row_ids: &std::collections::HashSet<String>,
) -> Result<Option<String>, QueryError> {
    let payload = serde_json::Value::Object(payload_from_insert_row(
        target_fields,
        source_row,
        context.session,
    )?);
    execute_insert_payload(context, &payload, affected_row_ids)
}

fn execute_insert_payload(
    context: &InsertExecutionContext<'_>,
    payload: &serde_json::Value,
    affected_row_ids: &std::collections::HashSet<String>,
) -> Result<Option<String>, QueryError> {
    let maybe_conflict_id = find_insert_conflict_row_id(
        context.cassie,
        context.session,
        context.statement,
        payload,
        context.schema,
        context.controls,
    )?;
    if let (Some(session), Some(id)) = (context.session, maybe_conflict_id.as_deref()) {
        context.cassie.check_repeatable_conflict_row(
            session,
            &context.statement.table,
            id,
            context.controls,
        )?;
    }
    match (context.statement.on_conflict.as_ref(), maybe_conflict_id) {
        (Some(on_conflict), Some(conflict_id)) => match &on_conflict.action {
            crate::sql::ast::InsertConflictAction::DoNothing => {
                // PostgreSQL coerces the proposed row to the column domains
                // before it detects the conflict, so a violating value still fails.
                context.cassie.validate_domain_columns(
                    context.session,
                    &context.statement.table,
                    context.schema,
                    payload,
                    None,
                )?;
                // It also checks the row's own constraints first. A row with a
                // claim had that check before the statement waited for its key.
                if let (Some(session), None) = (context.session, context.claim_row) {
                    context.cassie.prepare_upsert_candidate(
                        session,
                        &context.statement.table,
                        payload.clone(),
                    )?;
                }
                Ok(None)
            }
            crate::sql::ast::InsertConflictAction::DoUpdate {
                assignments,
                filter,
                ..
            } => {
                // The proposed row is coerced to the column domains before the
                // conflict is handled, so it must satisfy them on its own.
                context.cassie.validate_domain_columns(
                    context.session,
                    &context.statement.table,
                    context.schema,
                    payload,
                    None,
                )?;
                reject_second_conflict_update(context, &conflict_id, affected_row_ids)?;
                conflict_intents::update_conflicting_row(
                    context,
                    payload,
                    &conflict_id,
                    assignments,
                    filter.as_ref(),
                )
            }
        },
        (_, Some(_)) => Err(QueryError::General(
            "INSERT conflict detected without ON CONFLICT clause".to_string(),
        )),
        (_, None) => match context.cassie.write_document_for_session(
            context.session,
            &context.statement.table,
            None,
            payload.clone(),
            context.apply_defaults,
            context.statement.on_conflict.is_some(),
        ) {
            Ok(row_id) => {
                if context.statement.on_conflict.is_some() {
                    if let Some(session) = context
                        .session
                        .filter(|session| session.is_transaction_active())
                    {
                        session.stage_conflict_intent(
                            context.conflict_source()?,
                            &row_id,
                            payload,
                            0..1,
                            context.controls,
                        )?;
                    }
                }
                Ok(Some(row_id))
            }
            Err(error @ cassie_runtime::CassieError::UniqueViolation { .. })
                if context.statement.on_conflict.is_some()
                    && !context
                        .session
                        .is_some_and(CassieSession::is_transaction_active) =>
            {
                resolve_autocommit_insert_conflict(context, payload, error, affected_row_ids)
            }
            Err(error) => Err(QueryError::from(error)),
        },
    }
}

/// The row that `RETURNING` reads for the inserted or updated `row_id`.
fn insert_returning_row(
    context: &InsertExecutionContext<'_>,
    row_id: &str,
) -> Result<Option<BatchRow>, QueryError> {
    let statement = context.statement;
    if statement.returning.is_empty() || row_id.is_empty() {
        return Ok(None);
    }
    let document = context
        .cassie
        .get_document_for_session(context.session, &statement.table, row_id)
        .map_err(QueryError::from)?
        .ok_or_else(|| {
            QueryError::General(format!(
                "affected row '{row_id}' was not found in '{}'",
                statement.table
            ))
        })?;
    let row = inserted_row_to_batch_row(row_id, context.schema, &document.payload);
    // A RETURNING subquery sees the inserted row under the target alias.
    // Keep the unqualified entries for ordinary RETURNING and wildcard output.
    let row = if let Some(alias) = &statement.alias {
        let qualifier = crate::catalog::canonical_identifier_component(alias);
        let values = row.into_entries();
        let aliases = values
            .iter()
            .enumerate()
            .map(|(index, (field, _))| {
                let name = crate::sql::ColumnIdentifierPath::stored_field_key(field);
                (format!("{qualifier}.{name}").into(), index)
            })
            .collect();
        BatchRow::with_aliases(values, aliases)
    } else {
        row
    };
    Ok(Some(match &statement.returning_aliases {
        Some(aliases) => {
            let before = context
                .conflict_images
                .and_then(|images| images.borrow_mut().remove(row_id));
            with_row_images(row, context.schema, aliases, before.as_ref())
        }
        None => row,
    }))
}

/// The `RETURNING` row shape when it names `OLD`/`NEW` row images.
fn row_image_schema(
    statement: &crate::sql::ast::InsertStatement,
    schema: &CollectionSchema,
) -> Option<CollectionSchema> {
    statement.returning_aliases.as_ref().map(|aliases| {
        super::dml_joined::joined_returning_schema(
            schema,
            &statement
                .alias
                .clone()
                .unwrap_or_else(|| crate::catalog::local_name(&statement.table)),
            &[],
            Some(aliases),
            false,
        )
    })
}

/// Adds the `OLD`/`NEW` row images to an `INSERT ... RETURNING` row; `OLD` is
/// the conflicting row's prior state, or NULL for an inserted row.
fn with_row_images(
    row: BatchRow,
    schema: &CollectionSchema,
    aliases: &crate::sql::ast::ReturningAliases,
    before: Option<&serde_json::Value>,
) -> BatchRow {
    let after = serde_json::Value::Object(
        schema
            .fields
            .iter()
            .filter_map(|field| {
                row.get(&field.name)
                    .and_then(|value| super::value_to_json(value).ok())
                    .map(|value| (field.name.clone(), value))
            })
            .collect(),
    );
    let (mut values, aliases_index) = row.into_parts();
    values.extend(super::dml_joined::row_image_entries(
        schema,
        Some(aliases),
        before,
        Some(&after),
    ));
    BatchRow::with_aliases(values, aliases_index)
}

/// Whether an `INSERT` without a column list gets its values from a `SELECT *`
/// that is too narrow, and which columns the values are for is not certain:
///
/// - `*` passes on the hidden row identity of a table without an `id`, and a
///   `WITH` query that ran once keeps no mark of it;
/// - a column left out takes a sequence default, which the privilege check
///   cannot see before the values are counted.
fn short_star_is_unclear(
    cassie: &Cassie,
    statement: &crate::sql::ast::InsertStatement,
    schema: &CollectionSchema,
    width: usize,
) -> bool {
    let InsertSource::Select(select) = &statement.source else {
        return false;
    };
    let Some(left_out) = schema.fields.get(width..) else {
        return false;
    };
    if !statement.columns.is_empty()
        || left_out.is_empty()
        || !crate::sql::binder::has_star(&select.projection)
    {
        return false;
    }
    !statement.ctes.is_empty()
        || !select.ctes.is_empty()
        || !crate::sql::binder::passes_no_identity(select, width, &cassie.catalog)
        || cassie
            .catalog
            .get_constraints(&statement.table)
            .iter()
            .filter(|constraint| constraint.default_sequence.is_some())
            .any(|constraint| {
                left_out
                    .iter()
                    .any(|field| field.name.eq_ignore_ascii_case(&constraint.field))
            })
}

fn insert_target_fields(
    statement: &crate::sql::ast::InsertStatement,
    schema: &CollectionSchema,
    value_count: usize,
) -> Result<Vec<FieldMeta>, QueryError> {
    if statement.columns.is_empty() {
        // The columns after the last value take their default. `DEFAULT VALUES`
        // supplies no value.
        let Some(fields) = schema.fields.get(..value_count) else {
            return Err(cassie_runtime::CassieError::Parse(
                "INSERT has more expressions than target columns".to_string(),
            )
            .into());
        };
        return Ok(fields.to_vec());
    }

    if statement.columns.len() != value_count {
        return Err(cassie_runtime::CassieError::Parse(format!(
            "INSERT column/value counts mismatch: {} columns, {value_count} values",
            statement.columns.len()
        ))
        .into());
    }

    statement
        .columns
        .iter()
        .map(|column| {
            schema
                .fields
                .iter()
                .find(|field| field.name == *column)
                .cloned()
                .ok_or_else(|| {
                    QueryError::General(format!(
                        "INSERT target column '{}' does not exist in '{}'",
                        column, statement.table
                    ))
                })
        })
        .collect()
}

fn insert_expr_to_value(expr: &Expr, params: &[Value]) -> Result<Value, String> {
    match expr {
        Expr::StringLiteral(value) => Ok(Value::String(value.clone())),
        Expr::NumberLiteral(value) => {
            number_literal_to_json(*value).map(|value| json_to_value(&value))
        }
        Expr::IntegerLiteral(value) => Ok(Value::Int64(*value)),
        Expr::BoolLiteral(value) => Ok(Value::Bool(*value)),
        Expr::Null => Ok(Value::Null),
        Expr::Param(index) => params
            .get(*index)
            .ok_or_else(|| format!("missing bind parameter ${}", index + 1))
            .cloned(),
        Expr::NumericLiteral(_)
        | Expr::Column(_)
        | Expr::Case { .. }
        | Expr::Function(_)
        | Expr::IsNull { .. }
        | Expr::TruthTest { .. }
        | Expr::InList { .. }
        | Expr::Between { .. }
        | Expr::Like { .. }
        | Expr::Not { .. }
        | Expr::RowCompare(_)
        | Expr::UnaryNumeric { .. }
        | Expr::IntegerNegate { .. }
        | Expr::Cast { .. }
        | Expr::Collate { .. }
        | Expr::ArraySubscript { .. }
        | Expr::Exists(_)
        | Expr::Subquery(_)
        | Expr::Binary {
            left: _,
            op: _,
            right: _,
        } => Err("INSERT VALUES only supports literals and bind parameters".to_string()),
    }
}

fn number_literal_to_json(value: f64) -> Result<serde_json::Value, String> {
    if !value.is_finite() {
        return Err("INSERT VALUES requires finite numeric literals".to_string());
    }
    if let Some(integer) = integral_json_number(value) {
        return Ok(serde_json::Value::Number(integer));
    }
    serde_json::Number::from_f64(value)
        .map(serde_json::Value::Number)
        .ok_or_else(|| "INSERT VALUES requires finite numeric literals".to_string())
}
