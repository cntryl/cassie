//! Binding and schemas for FROM table functions.
use super::{
    validate_expression, BindingContext, Catalog, DataType, Expr, FunctionCall, HashMap, HashSet,
    QuerySource, Schema,
};
use crate::sql::ast::TableFunctionForm;
use cassie_runtime::CassieError;
fn validate_series(
    function: &FunctionCall,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if !(2..=4).contains(&function.args.len()) || function.has_modifiers() {
        return Err(crate::sql::series_signature::undefined());
    }
    for argument in &function.args {
        validate_expression(argument, lateral_fields, &HashSet::new(), false)?;
    }
    Ok(())
}

fn validate_partition_ancestors(
    function: &FunctionCall,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let [argument] = function.args.as_slice() else {
        return Err(CassieError::Execution(
            "pg_partition_ancestors requires one regclass argument".into(),
        ));
    };
    if function.has_modifiers() {
        return Err(CassieError::Execution(
            "pg_partition_ancestors does not accept aggregate modifiers".into(),
        ));
    }
    validate_expression(argument, lateral_fields, &HashSet::new(), false)
}

fn validate_table_function(
    function: &FunctionCall,
    form: Option<&TableFunctionForm>,
    lateral_fields: &HashSet<String>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if function
        .name
        .eq_ignore_ascii_case(crate::sql::ast::SELECT_SET_FUNCTIONS)
    {
        if function.args.is_empty() || function.has_modifiers() {
            return Err(CassieError::Execution(
                "SELECT-list set function source requires calls".into(),
            ));
        }
        for argument in &function.args {
            let Expr::Function(call) = argument else {
                return Err(CassieError::Execution(
                    "SELECT-list set function source requires function calls".into(),
                ));
            };
            validate_table_function(call, None, lateral_fields, catalog, context)?;
        }
        return Ok(());
    }
    if crate::sql::table_sources::is_partition_ancestors(&function.name) {
        return validate_partition_ancestors(function, lateral_fields);
    }
    if crate::sql::table_sources::is_series(&function.name) {
        return validate_series(function, lateral_fields);
    }
    if crate::sql::functions::graph_weighted::is_weighted_paths(&function.name) {
        return super::weighted_paths::validate(function, lateral_fields);
    }
    if crate::sql::table_sources::is_unnest(&function.name) {
        return validate_unnest(function, lateral_fields);
    }
    if let Some(source) = crate::sql::table_sources::json_element_source(&function.name) {
        return validate_json_element_function(function, source, lateral_fields);
    }
    if let Some(result) = super::record_sources::validate(function, form, lateral_fields) {
        return result;
    }
    if crate::sql::functions::is_server_file_helper(&function.name) {
        return Err(crate::sql::functions::reject_server_file_access());
    }
    if crate::sql::table_sources::is_json_path_query(&function.name)
        || crate::sql::table_sources::is_object_keys(&function.name)
    {
        return validate_json_source(function, lateral_fields);
    }
    let modules = crate::sql::functions::is_loaded_modules(&function.name);
    let options = crate::sql::functions::is_options_table(&function.name);
    if (modules && !function.args.is_empty()) || (options && function.args.len() != 1) {
        return Err(CassieError::Execution(format!(
            "function {}(...) does not exist",
            function.name
        )));
    }
    let expected = if modules {
        0
    } else if options {
        1
    } else {
        match function.name.to_ascii_lowercase().as_str() {
            "pg_input_error_info" | "pg_catalog.pg_input_error_info" => 2,
            "pg_show_all_settings" | "pg_catalog.pg_show_all_settings" => 0,
            name if crate::sql::functions::is_available_extensions(name) => 0,
            name if crate::sql::functions::is_identify_object(name) => 3,
            name if crate::sql::functions::graph_types::is_table_function(name) => {
                crate::sql::functions::graph_types::table_arity(name)
            }
            _ => {
                for argument in &function.args {
                    validate_expression(argument, lateral_fields, &HashSet::new(), false)?;
                }
                return super::function_validation::validate_function_calls(
                    vec![function.clone()],
                    false,
                    catalog,
                    context,
                );
            }
        }
    };
    if function.args.len() != expected {
        return Err(CassieError::Planner(format!(
            "{} requires {} arguments",
            function.name, expected
        )));
    }
    for arg in &function.args {
        validate_expression(arg, lateral_fields, &HashSet::new(), false)?;
    }
    Ok(())
}

fn validate_json_source(
    function: &FunctionCall,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if crate::sql::table_sources::is_json_path_query(&function.name) {
        if !(2..=4).contains(&function.args.len()) || function.has_modifiers() {
            return Err(CassieError::Execution(format!(
                "function {}(jsonb, jsonpath, jsonb, boolean) does not exist",
                function.name
            )));
        }
        for arg in &function.args {
            validate_expression(arg, lateral_fields, &HashSet::new(), false)?;
        }
        return Ok(());
    }
    if crate::sql::table_sources::is_object_keys(&function.name) {
        if function.args.len() != 1 || function.has_modifiers() {
            return Err(CassieError::Execution(format!(
                "function {}(...) does not exist",
                function.name
            )));
        }
        validate_expression(&function.args[0], lateral_fields, &HashSet::new(), false)?;
        return Ok(());
    }
    Ok(())
}

fn validate_unnest(
    function: &FunctionCall,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if function.args.is_empty() || function.has_modifiers() {
        return Err(CassieError::Execution(
            "function unnest(...) does not exist".into(),
        ));
    }
    for argument in &function.args {
        if matches!(argument, Expr::Null | Expr::StringLiteral(_)) {
            return Err(CassieError::AmbiguousFunction(
                "function unnest(unknown) is not unique".into(),
            ));
        }
        validate_expression(argument, lateral_fields, &HashSet::new(), false)?;
    }
    crate::sql::table_sources::unnest_columns(function, false, |argument| {
        super::inference::infer_expr_type(
            argument,
            &Schema { fields: Vec::new() },
            &HashMap::new(),
            &[],
        )
    })?;
    Ok(())
}

/// Exactly one document argument; family typing happens in `source_bindings`.
fn validate_json_element_function(
    function: &FunctionCall,
    source: crate::sql::table_sources::JsonElementSource,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let undefined = || {
        CassieError::from(cassie_runtime::DiagnosticError::new(
            "42883",
            format!("function {}(...) does not exist", source.function_name()),
        ))
    };
    let [argument] = function.args.as_slice() else {
        return Err(undefined());
    };
    if function.has_modifiers() {
        return Err(undefined());
    }
    validate_expression(argument, lateral_fields, &HashSet::new(), false)?;
    // The json/jsonb family check needs column types and runs at the typed bind stage.
    Ok(())
}

/// Records the database's `graph_element_ref` type on a `path_steps` call so its `vertex` and
/// `edge` columns have that type (#1256). Other calls keep their form.
fn graph_element_form(
    function: &FunctionCall,
    form: Option<Box<TableFunctionForm>>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<Box<TableFunctionForm>> {
    if form.is_some() || !crate::sql::functions::graph_types::has_element_columns(&function.name) {
        return form;
    }
    catalog.graph_descriptors(&context.database).map(|graph| {
        Box::new(TableFunctionForm::GraphElements(DataType::Composite(
            graph.element_ref,
        )))
    })
}

/// The columns of a function whose column names are fixed, or `None` for a
/// scalar function, which gives one column of its result type.
fn declared_columns(source: &QuerySource) -> Option<Vec<(String, DataType)>> {
    let QuerySource::TableFunction {
        name,
        function,
        with_ordinality,
        form,
        ..
    } = source
    else {
        return Some(Vec::new());
    };
    if crate::sql::table_sources::is_series(&function.name)
        || crate::sql::table_sources::is_partition_ancestors(&function.name)
    {
        let kind = if crate::sql::table_sources::is_partition_ancestors(&function.name) {
            DataType::ObjectId(crate::types::ObjectIdKind::RegClass)
        } else {
            DataType::Null
        };
        let mut columns = vec![(crate::sql::table_sources::physical_name(0), kind)];
        if *with_ordinality {
            columns.push((
                crate::sql::table_sources::physical_name(1),
                DataType::BigInt,
            ));
        }
        return Some(columns);
    }
    if crate::sql::table_sources::is_unnest(&function.name) {
        let columns =
            crate::sql::table_sources::unnest_columns(function, *with_ordinality, |argument| {
                super::inference::infer_expr_type(
                    argument,
                    &Schema { fields: Vec::new() },
                    &HashMap::new(),
                    &[],
                )
            });
        return Some(columns.unwrap_or_default());
    }
    if function
        .name
        .eq_ignore_ascii_case(crate::sql::ast::SELECT_SET_FUNCTIONS)
    {
        let columns = function
            .args
            .iter()
            .enumerate()
            .map(|(index, argument)| {
                let data_type = super::inference::infer_expr_type(
                    argument,
                    &Schema { fields: Vec::new() },
                    &HashMap::new(),
                    &[],
                )
                .unwrap_or(DataType::Null);
                (crate::sql::table_sources::physical_name(index), data_type)
            })
            .collect();
        return Some(columns);
    }
    if let Some(json) = crate::sql::table_sources::json_element_source(&function.name) {
        return Some(crate::sql::table_sources::json_element_columns(
            json,
            *with_ordinality,
        ));
    }
    if crate::sql::functions::graph_weighted::is_weighted_paths(&function.name) {
        return Some(super::weighted_paths::columns(form.as_deref()));
    }
    if let Some(columns) = crate::sql::table_sources::record_output_columns(
        function,
        *with_ordinality,
        form.as_deref(),
    ) {
        return Some(columns);
    }
    if crate::sql::table_sources::is_json_path_query(name) {
        let mut columns = vec![("value".to_string(), DataType::Jsonb)];
        if *with_ordinality {
            columns.push(("ordinality".to_string(), DataType::BigInt));
        }
        return Some(columns);
    }
    if crate::sql::table_sources::is_object_keys(name) {
        let mut columns = vec![(crate::sql::table_sources::physical_name(0), DataType::Text)];
        if *with_ordinality {
            columns.push((
                crate::sql::table_sources::physical_name(1),
                DataType::BigInt,
            ));
        }
        return Some(columns);
    }
    catalog_columns(name, form.as_deref())
}

fn catalog_columns(
    name: &str,
    form: Option<&TableFunctionForm>,
) -> Option<Vec<(String, DataType)>> {
    if let Some(TableFunctionForm::GraphElements(element)) = form {
        if let Some(columns) =
            crate::sql::functions::graph_types::table_columns_typed(name, element)
        {
            return Some(columns);
        }
    }
    if let Some(columns) = crate::sql::functions::catalog_table_columns(name) {
        return Some(columns);
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "pg_show_all_settings" | "pg_catalog.pg_show_all_settings"
    ) {
        return Some(vec![
            ("name".to_string(), DataType::Text),
            ("setting".to_string(), DataType::Text),
            ("unit".to_string(), DataType::Text),
            ("category".to_string(), DataType::Text),
            ("short_desc".to_string(), DataType::Text),
            ("extra_desc".to_string(), DataType::Text),
            ("context".to_string(), DataType::Text),
            ("vartype".to_string(), DataType::Text),
            ("source".to_string(), DataType::Text),
            ("min_val".to_string(), DataType::Text),
            ("max_val".to_string(), DataType::Text),
            ("enumvals".to_string(), DataType::Text),
            ("boot_val".to_string(), DataType::Text),
            ("reset_val".to_string(), DataType::Text),
            ("sourcefile".to_string(), DataType::Text),
            ("sourceline".to_string(), DataType::BigInt),
            ("pending_restart".to_string(), DataType::Boolean),
        ]);
    }
    None
}

/// The one column of a scalar function in `FROM`, and its ordinality.
fn scalar_columns(
    function: &FunctionCall,
    with_ordinality: bool,
    outer: Option<&Schema>,
    functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Vec<(String, DataType)> {
    let empty = Schema { fields: Vec::new() };
    let data_type = super::inference::infer_expr_type(
        &Expr::Function(Box::new(function.clone())),
        outer.unwrap_or(&empty),
        functions,
        parameter_types,
    )
    .unwrap_or(DataType::Null);
    let mut columns = vec![(crate::sql::table_sources::physical_name(0), data_type)];
    if with_ordinality {
        columns.push((
            crate::sql::table_sources::physical_name(1),
            DataType::BigInt,
        ));
    }
    columns
}

pub(super) fn columns(source: &QuerySource) -> Vec<(String, DataType)> {
    let QuerySource::TableFunction {
        function,
        with_ordinality,
        ..
    } = source
    else {
        return Vec::new();
    };
    declared_columns(source)
        .unwrap_or_else(|| scalar_columns(function, *with_ordinality, None, &HashMap::new(), &[]))
}

pub(super) fn typed_columns(
    source: &QuerySource,
    outer: Option<&Schema>,
    functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Vec<(String, DataType)>, CassieError> {
    if let QuerySource::TableFunction {
        function,
        with_ordinality,
        lateral,
        ..
    } = source
    {
        // Without the relations to the left, only the names can be told.
        let is_untyped = *lateral && outer.is_none();
        if function
            .name
            .eq_ignore_ascii_case(crate::sql::ast::SELECT_SET_FUNCTIONS)
        {
            let mut columns = Vec::new();
            for (index, argument) in function.args.iter().enumerate() {
                let Expr::Function(call) = argument else {
                    continue;
                };
                let child = QuerySource::TableFunction {
                    name: call.name.clone(),
                    function: (**call).clone(),
                    lateral: true,
                    with_ordinality: false,
                    form: None,
                };
                let data_type = typed_columns(&child, outer, functions, parameter_types)?
                    .into_iter()
                    .next()
                    .map_or(DataType::Null, |(_, data_type)| data_type);
                columns.push((crate::sql::table_sources::physical_name(index), data_type));
            }
            return Ok(columns);
        }
        if crate::sql::table_sources::is_series(&function.name) {
            let empty = Schema { fields: Vec::new() };
            let resolved = crate::sql::series_signature::resolve(function, |argument| {
                super::inference::infer_expr_type(
                    argument,
                    outer.unwrap_or(&empty),
                    functions,
                    parameter_types,
                )
            });
            if is_untyped && resolved.is_err() {
                return Ok(columns(source));
            }
            let signature = resolved?;
            let mut columns = vec![(
                crate::sql::table_sources::physical_name(0),
                signature.output,
            )];
            if *with_ordinality {
                columns.push((
                    crate::sql::table_sources::physical_name(1),
                    DataType::BigInt,
                ));
            }
            return Ok(columns);
        }
        if crate::sql::table_sources::is_unnest(&function.name) {
            let empty = Schema { fields: Vec::new() };
            let typed =
                crate::sql::table_sources::unnest_columns(function, *with_ordinality, |argument| {
                    super::inference::infer_expr_type(
                        argument,
                        outer.unwrap_or(&empty),
                        functions,
                        parameter_types,
                    )
                });
            if is_untyped && typed.is_err() {
                return Ok(columns(source));
            }
            return typed;
        }
        if let Some(columns) = declared_columns(source) {
            return Ok(columns);
        }
        return Ok(scalar_columns(
            function,
            *with_ordinality,
            outer,
            functions,
            parameter_types,
        ));
    }
    Ok(Vec::new())
}

pub(super) fn bind(
    source: QuerySource,
    catalog: &Catalog,
    lateral_fields: &HashSet<String>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    if matches!(&source, QuerySource::TableFunction { function, .. } if crate::sql::table_sources::is_graph_table(&function.name))
    {
        return super::graph_table::bind(source, catalog, lateral_fields, context);
    }
    let QuerySource::TableFunction {
        name,
        mut function,
        lateral,
        with_ordinality,
        form,
    } = source
    else {
        unreachable!("table function binding requires a table function");
    };
    validate_table_function(&function, form.as_deref(), lateral_fields, catalog, context)?;
    let form = graph_element_form(&function, form, catalog, context);
    if crate::sql::table_sources::is_generated(&function.name) {
        return Ok(QuerySource::TableFunction {
            name,
            function,
            lateral,
            with_ordinality,
            form,
        });
    }
    if crate::sql::functions::graph_weighted::is_weighted_paths(&function.name) {
        return Ok(super::weighted_paths::bind(
            QuerySource::TableFunction {
                name,
                function,
                lateral,
                with_ordinality,
                form,
            },
            catalog,
            context,
        ));
    }
    if crate::sql::functions::is_options_table(&function.name) {
        bind_options_argument(&mut function.args[0])?;
        let modifier = if function.is_distinct() {
            Some("DISTINCT")
        } else if !function.order_by.is_empty() {
            Some("ORDER BY")
        } else if function.filter.is_some() {
            Some("FILTER")
        } else {
            None
        };
        if let Some(modifier) = modifier {
            return Err(CassieError::Execution(format!(
                "{modifier} specified, but {} is not an aggregate function",
                function.name
            )));
        }
    }
    Ok(QuerySource::TableFunction {
        name,
        function,
        lateral,
        with_ordinality,
        form,
    })
}

fn bind_options_argument(arg: &mut Expr) -> Result<(), CassieError> {
    if matches!(arg, Expr::Param(_))
        || matches!(arg,Expr::Cast{expr,data_type:DataType::Array(_),..} if matches!(expr.as_ref(),Expr::Param(_)))
    {
        return Err(CassieError::Unsupported(
            "native TEXT[] parameter identity remains pending under #793".into(),
        ));
    }
    if matches!(arg, Expr::StringLiteral(_) | Expr::Null) {
        let original = std::mem::replace(arg, Expr::Null);
        *arg = Expr::Cast {
            expr: Box::new(original),
            data_type: DataType::Array(Box::new(DataType::Text)),
            source_type: None,
            identity: crate::sql::ast::CastIdentity::Scalar,
        };
        return Ok(());
    }
    let inferred = super::inference::infer_expr_type(
        arg,
        &Schema { fields: Vec::new() },
        &HashMap::new(),
        &[],
    );
    if inferred.is_some_and(|data_type| {
        data_type != DataType::Null && data_type != DataType::Array(Box::new(DataType::Text))
    }) {
        return Err(CassieError::Execution(
            "function pg_options_to_table(...) does not exist".into(),
        ));
    }
    Ok(())
}
