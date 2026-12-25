//! Existing catalog/graph table-function dispatch and selected generated sources.
use super::{
    batch, filter, finalize_source_batches, jsonpath_table, source_graph_types, source_options,
    BatchRow, QueryError, QuerySource, SourceExecution, SourceExecutionEnv, Value,
};

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    outer_row: Option<&BatchRow>,
    qualify: bool,
    row_budget: Option<usize>,
    ctes: &super::CteContext,
) -> SourceExecution {
    let QuerySource::TableFunction {
        name,
        function,
        lateral,
        with_ordinality,
        form,
    } = source
    else {
        unreachable!("table function dispatch requires a table function");
    };
    let outer = if *lateral { outer_row } else { None };
    if function
        .name
        .eq_ignore_ascii_case(crate::sql::ast::SELECT_SET_FUNCTIONS)
    {
        return execute_select_set_functions(env, function, outer, qualify, row_budget, ctes);
    }
    if let Some(result) = generated_source(
        env,
        function,
        (form.as_deref(), *with_ordinality),
        (outer_row, row_budget),
        ctes,
    ) {
        return result;
    }
    if crate::sql::table_sources::is_object_keys(&function.name) {
        return execute_object_keys(
            env,
            function,
            *with_ordinality,
            outer,
            qualify,
            row_budget,
            ctes,
        );
    }
    if crate::sql::functions::is_options_table(&function.name) {
        let batches = source_options::execute(env, &function.args[0], outer_row, ctes)?;
        return finalize_source_batches(env, batches, Vec::new(), qualify, name);
    }
    if crate::sql::table_sources::is_partition_ancestors(&function.name) {
        // Evaluate the bound regclass argument even for an empty result, so
        // ordinary object-name resolution and argument errors are observable.
        let _arguments = evaluate_args(env, function, outer, ctes)?;
        return finalize_source_batches(env, Vec::new(), Vec::new(), qualify, name);
    }
    if crate::sql::functions::is_loaded_modules(&function.name) {
        env.controls.check_interruption()?;
        // Native plugin loading is absent from the current Cassie profile.
        return finalize_source_batches(env, Vec::new(), Vec::new(), qualify, name);
    }
    if crate::sql::functions::is_available_extensions(&function.name) {
        let rows = cassie_catalog::virtual_views::extensions::available_function_rows()
            .into_iter()
            .map(BatchRow::new)
            .collect();
        let batches = batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE);
        return finalize_source_batches(env, batches, Vec::new(), qualify, name);
    }
    if crate::sql::functions::is_identify_object(&function.name) {
        return super::source_identify_object::execute(env, name, function, outer, qualify, ctes);
    }
    if crate::sql::functions::graph_weighted::is_weighted_paths(&function.name) {
        return super::source_graph_table::execute_weighted(
            env, name, function, outer, qualify, ctes,
        );
    }
    if let Some(result) = source_graph_types::dispatch(env, name, function, outer, qualify, ctes) {
        return result;
    }
    if crate::sql::functions::is_pg_input_error_info(&function.name) {
        return execute_pg_input_error_info(env, name, function, outer, qualify, ctes);
    }
    if matches!(
        function.name.to_ascii_lowercase().as_str(),
        "pg_show_all_settings" | "pg_catalog.pg_show_all_settings"
    ) {
        return execute_settings(env, name, qualify);
    }
    if crate::sql::table_sources::is_json_path_query(&function.name) {
        return execute_jsonpath(env, name, function, outer, *with_ordinality, qualify);
    }
    execute_scalar(env, name, function, outer, *with_ordinality, qualify, ctes)
}

fn generated_source(
    env: &SourceExecutionEnv<'_>,
    function: &crate::sql::ast::FunctionCall,
    (form, with_ordinality): (Option<&crate::sql::ast::TableFunctionForm>, bool),
    (outer_row, row_budget): (Option<&BatchRow>, Option<usize>),
    ctes: &super::CteContext,
) -> Option<SourceExecution> {
    if crate::sql::table_sources::is_series(&function.name) {
        return Some(super::source_series::execute(
            env,
            function,
            with_ordinality,
            outer_row,
            row_budget,
            ctes,
        ));
    }
    if crate::sql::table_sources::is_unnest(&function.name) {
        return Some(super::source_set_function::execute(
            env,
            function,
            with_ordinality,
            outer_row,
            row_budget,
            ctes,
        ));
    }
    if let Some(result) = super::source_json_records::dispatch(
        env,
        function,
        (form, with_ordinality),
        (outer_row, row_budget),
        ctes,
    ) {
        return Some(result);
    }
    if crate::sql::table_sources::json_element_source(&function.name).is_some() {
        return Some(super::source_json_elements::execute(
            env,
            function,
            with_ordinality,
            outer_row,
            row_budget,
            ctes,
        ));
    }
    None
}

fn execute_scalar(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    function: &crate::sql::ast::FunctionCall,
    outer: Option<&BatchRow>,
    with_ordinality: bool,
    qualify: bool,
    ctes: &super::CteContext,
) -> SourceExecution {
    let empty = BatchRow::new(Vec::new());
    let row = outer.unwrap_or(&empty);
    let expression = crate::sql::ast::Expr::Function(Box::new(function.clone()));
    let _scratch =
        env.controls
            .reserve_query_memory(super::source_set_function::argument_scratch(
                &expression,
                env.params,
                row,
            )?)?;
    let memory = filter::EvaluationMemory::new(env.controls)?;
    let value = super::source_set_function::argument_value(env, &expression, row, ctes, &memory)?;
    let column = crate::sql::table_sources::physical_name(0);
    let mut values = vec![(column.into(), value)];
    if with_ordinality {
        values.push((
            crate::sql::table_sources::physical_name(1).into(),
            Value::Int64(1),
        ));
    }
    let rows = vec![BatchRow::from_projected_values(values)];
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        name,
    )
}

fn execute_select_set_functions(
    env: &SourceExecutionEnv<'_>,
    function: &crate::sql::ast::FunctionCall,
    outer: Option<&BatchRow>,
    qualify: bool,
    row_budget: Option<usize>,
    ctes: &super::CteContext,
) -> SourceExecution {
    let mut columns = Vec::new();
    for argument in &function.args {
        let crate::sql::ast::Expr::Function(call) = argument else {
            return Err(QueryError::General(
                "invalid SELECT-list set function source".into(),
            ));
        };
        let child = QuerySource::TableFunction {
            name: call.name.clone(),
            function: (**call).clone(),
            lateral: true,
            with_ordinality: false,
            form: None,
        };
        let (batches, _) = execute(env, &child, outer, false, row_budget, ctes)?;
        let mut values = Vec::new();
        for row in batches.into_iter().flatten() {
            values.push(
                row.entries()
                    .first()
                    .map_or(Value::Null, |(_, value)| value.clone()),
            );
        }
        columns.push(values);
    }
    let length = columns
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(row_budget.unwrap_or(usize::MAX));
    let mut rows = Vec::new();
    rows.try_reserve_exact(length)
        .map_err(|error| QueryError::General(format!("cannot retain SRF rows: {error}")))?;
    for row_index in 0..length {
        let mut values = Vec::new();
        for (column_index, column) in columns.iter().enumerate() {
            values.push((
                crate::sql::table_sources::physical_name(column_index).into(),
                column.get(row_index).cloned().unwrap_or(Value::Null),
            ));
        }
        rows.push(BatchRow::from_projected_values(values));
    }
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        &function.name,
    )
}

fn execute_object_keys(
    env: &SourceExecutionEnv<'_>,
    function: &crate::sql::ast::FunctionCall,
    ordinal: bool,
    outer: Option<&BatchRow>,
    qualify: bool,
    row_budget: Option<usize>,
    ctes: &super::CteContext,
) -> SourceExecution {
    let mut each = function.clone();
    each.name = if function.name.to_ascii_lowercase().contains("jsonb_") {
        "jsonb_each".to_owned()
    } else {
        "json_each".to_owned()
    };
    let (batches, _) =
        super::source_json_elements::execute(env, &each, ordinal, outer, row_budget, ctes)?;
    let mut rows = Vec::new();
    for row in batches.into_iter().flatten() {
        let mut values = vec![(
            crate::sql::table_sources::physical_name(0).into(),
            row.entries()
                .first()
                .map_or(Value::Null, |(_, value)| value.clone()),
        )];
        if ordinal {
            values.push((
                crate::sql::table_sources::physical_name(1).into(),
                row.entries()
                    .last()
                    .map_or(Value::Null, |(_, value)| value.clone()),
            ));
        }
        rows.push(BatchRow::from_projected_values(values));
    }
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        &function.name,
    )
}

fn execute_jsonpath(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    function: &crate::sql::ast::FunctionCall,
    outer: Option<&BatchRow>,
    with_ordinality: bool,
    qualify: bool,
) -> SourceExecution {
    if !crate::sql::table_sources::is_json_path_query(&function.name) {
        return Err(QueryError::General(format!(
            "function {} does not exist",
            function.name
        )));
    }
    let (rows, _table_memory) = jsonpath_table::execute(env, function, outer, with_ordinality)?;
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        name,
    )
}

fn execute_settings(env: &SourceExecutionEnv<'_>, name: &str, qualify: bool) -> SourceExecution {
    let session = env.session.ok_or_else(|| {
        QueryError::General("pg_show_all_settings requires a session".to_string())
    })?;
    let rows = crate::app::all_session_settings()
        .iter()
        .map(|spec| {
            BatchRow::new(vec![
                ("name".into(), Value::String(spec.name.to_string())),
                (
                    "setting".into(),
                    Value::String(
                        session
                            .setting(spec.name)
                            .unwrap_or_else(|_| spec.default.to_string()),
                    ),
                ),
                ("unit".into(), Value::Null),
                (
                    "category".into(),
                    Value::String("Client Connection Defaults".to_string()),
                ),
                (
                    "short_desc".into(),
                    Value::String("Cassie compatibility setting".to_string()),
                ),
                ("extra_desc".into(), Value::Null),
                (
                    "context".into(),
                    Value::String(
                        if spec.kind == crate::app::SettingKind::Mutable {
                            "user"
                        } else {
                            "internal"
                        }
                        .to_string(),
                    ),
                ),
                ("vartype".into(), Value::String("string".to_string())),
                ("source".into(), Value::String("default".to_string())),
                ("min_val".into(), Value::Null),
                ("max_val".into(), Value::Null),
                ("enumvals".into(), Value::Null),
                ("boot_val".into(), Value::String(spec.default.to_string())),
                ("reset_val".into(), Value::String(spec.default.to_string())),
                ("sourcefile".into(), Value::Null),
                ("sourceline".into(), Value::Null),
                ("pending_restart".into(), Value::Bool(false)),
            ])
        })
        .collect::<Vec<_>>();
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        name,
    )
}

fn execute_pg_input_error_info(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    function: &crate::sql::ast::FunctionCall,
    outer_row: Option<&BatchRow>,
    qualify: bool,
    ctes: &super::CteContext,
) -> SourceExecution {
    let arguments = evaluate_args(env, function, outer_row, ctes)?;
    let args = &arguments.0;
    let input = args
        .first()
        .ok_or_else(|| QueryError::General("pg_input_error_info requires 2 arguments".into()))?;
    let type_name = args
        .get(1)
        .ok_or_else(|| QueryError::General("pg_input_error_info requires 2 arguments".into()))?;
    let (Value::String(input), Value::String(type_name)) = (input, type_name) else {
        return Err(QueryError::General(
            "pg_input_error_info arguments must be text".into(),
        ));
    };
    let data_type = crate::types::DataType::parse_sql(type_name).map_err(QueryError::General)?;
    let result = filter::character_arrays::validate_input(input, &data_type, Some(env.controls))
        .unwrap_or_else(|| {
            filter::cast_value(&Value::String(input.clone()), &data_type).map(|_| ())
        });
    if let Err(
        error @ QueryError::Cassie(
            cassie_runtime::CassieError::ResourceLimit(_)
            | cassie_runtime::CassieError::QueryCanceled
            | cassie_runtime::CassieError::DeadlineExceeded
            | cassie_runtime::CassieError::RestDeadlineExceeded,
        ),
    ) = result
    {
        return Err(error);
    }
    let rows = match result {
        Ok(()) => vec![BatchRow::new(vec![
            ("message".into(), Value::Null),
            ("detail".into(), Value::Null),
            ("hint".into(), Value::Null),
            ("sql_error_code".into(), Value::Null),
        ])],
        Err(error) => {
            let message = error.to_string();
            let cassie_error = cassie_runtime::CassieError::from(error);
            let code = cassie_error.descriptor().sql_state;
            vec![BatchRow::new(vec![
                ("message".into(), Value::String(message)),
                ("detail".into(), Value::Null),
                ("hint".into(), Value::Null),
                ("sql_error_code".into(), Value::String(code.to_owned())),
            ])]
        }
    };
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        Vec::new(),
        qualify,
        name,
    )
}

pub(super) fn evaluate_args(
    env: &SourceExecutionEnv<'_>,
    function: &crate::sql::ast::FunctionCall,
    outer_row: Option<&BatchRow>,
    ctes: &super::CteContext,
) -> Result<(Vec<Value>, cassie_runtime::controls::QueryMemoryReservation), QueryError> {
    env.controls.check_interruption()?;
    let empty = BatchRow::new(Vec::new());
    let row = outer_row.unwrap_or(&empty);
    let memory = filter::EvaluationMemory::new(env.controls)?;
    memory.grow(cassie_runtime::memory::retained::mul(
        function.args.len(),
        std::mem::size_of::<Value>(),
    )?)?;
    let mut arguments = Vec::new();
    arguments
        .try_reserve_exact(function.args.len())
        .map_err(|error| cassie_runtime::memory::owned::allocation_error(&error))?;
    for argument in &function.args {
        arguments.push(super::source_set_function::argument_value(
            env, argument, row, ctes, &memory,
        )?);
    }
    Ok((arguments, memory.into_reservation()))
}
