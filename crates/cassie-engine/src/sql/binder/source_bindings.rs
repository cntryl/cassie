//! Bind generated-source and nested array input identities in the concrete OID pass.
use super::coalesce_results::ResultTypes;
use super::common_element;
use super::cte_bodies::cte_is_modifying;
use super::text_assignment::is_character;
use super::{
    BindingContext, Catalog, Expr, HashMap, QuerySource, QueryStatement, SelectItem,
    SelectStatement,
};
use crate::sql::{
    ast::{CastIdentity, CommonTableExpression, CteQuery, FunctionCall, ParsedStatement},
    table_sources,
};
use crate::types::{DataType, Schema};
use cassie_runtime::CassieError;

#[path = "array_parameters.rs"]
pub(super) mod array_parameters;
#[path = "source_bindings_writes.rs"]
mod writes;

/// Which elements of `ARRAY[...]` stay as they are when the type of their value is
/// not known before the statement runs, such as that of a parameter which the
/// source of a write selects.
#[derive(Clone, Copy, Default)]
pub(super) struct Untyped {
    /// One that no other element gives a type. It is cast to text otherwise.
    keeps_alone: bool,
    /// One beside others that have a type. It is cast to that type otherwise.
    keeps_beside: bool,
}

impl Untyped {
    /// Each value reaches the column that stores the array with its own type.
    const KEPT: Self = Self {
        keeps_alone: true,
        keeps_beside: true,
    };

    /// For an array that is assigned to a column. Text holds a value of any type, so
    /// an element becomes text there, but not by way of the type of another element.
    fn of_column(self, column: &DataType) -> Self {
        let is_text = is_character(innermost(column));
        Self {
            keeps_alone: !is_text,
            keeps_beside: is_text || self.keeps_beside,
        }
    }
}

pub(crate) fn coerce_statement(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
) -> Result<(), CassieError> {
    statement_with_outer(
        statement,
        catalog,
        context,
        parameters,
        &HashMap::new(),
        None,
        Untyped::default(),
    )?;
    super::assigned_casts::Place {
        catalog,
        context,
        parameters,
    }
    .record(&mut statement.statement)
}

fn statement_with_outer(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
    ctes: &HashMap<String, Schema>,
    outer: Option<&ResultTypes>,
    untyped: Untyped,
) -> Result<(), CassieError> {
    match &mut statement.statement {
        QueryStatement::Select(select) => {
            select_inputs(select, catalog, context, parameters, ctes, outer, untyped)
        }
        QueryStatement::Explain(explain) => statement_with_outer(
            &mut explain.statement,
            catalog,
            context,
            parameters,
            ctes,
            outer,
            untyped,
        ),
        write => writes::Scope {
            catalog,
            context,
            parameters,
            ctes,
            outer,
            untyped,
        }
        .bind(write),
    }
}

fn select_inputs(
    select: &mut SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
    ctes: &HashMap<String, Schema>,
    outer: Option<&ResultTypes>,
    untyped: Untyped,
) -> Result<(), CassieError> {
    let is_needed = needed(select);
    if !is_needed && !select.ctes.iter().any(cte_needed) {
        return Ok(());
    }
    // Before writes had their own binding, a `WITH` query that writes was bound only
    // when the rest of the query had an array. So only then is an element of unknown
    // type cast to text here. Its type should come from the column that stores it:
    // #2604 asks for one rule for such values.
    let written = if is_needed { untyped } else { Untyped::KEPT };
    let mut scoped = select.clone();
    let names = ctes.keys().cloned().collect();
    super::boolean_contexts::resolve_nested_sources(&mut scoped, &names, catalog, context)?;
    let types = ResultTypes::for_scope_with_parameters(
        &scoped.source,
        &scoped.ctes,
        catalog,
        context,
        ctes,
        parameters,
    )?;
    let mut types = if let Some(outer) = outer {
        types.with_outer_fields(outer)
    } else {
        types
    };
    types.untyped = untyped;
    for cte in &mut select.ctes {
        let modifies = cte_is_modifying(cte);
        match &mut cte.query {
            CteQuery::Simple(statement) => statement_with_outer(
                statement,
                catalog,
                context,
                parameters,
                types.cte_schemas(),
                None,
                if modifies { written } else { untyped },
            )?,
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                statement_with_outer(
                    base,
                    catalog,
                    context,
                    parameters,
                    types.cte_schemas(),
                    None,
                    untyped,
                )?;
                statement_with_outer(
                    recursive,
                    catalog,
                    context,
                    parameters,
                    types.cte_schemas(),
                    None,
                    untyped,
                )?;
            }
        }
    }
    source(&mut select.source, &types, catalog, context, parameters)?;
    items(&mut select.projection, &types, catalog, context, parameters)?;
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
    {
        expression(expr, &types, catalog, context, parameters)?;
    }
    if let Some(set) = &mut select.set {
        select_inputs(
            &mut set.right,
            catalog,
            context,
            parameters,
            types.cte_schemas(),
            None,
            untyped,
        )?;
    }
    Ok(())
}

fn items(
    items: &mut [SelectItem],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
) -> Result<(), CassieError> {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => expression(expr, types, catalog, context, parameters)?,
            SelectItem::Function { function, .. } => {
                function_arguments(function, types, catalog, context, parameters)?;
            }
            SelectItem::WindowFunction { function, .. } => {
                for arg in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    expression(arg, types, catalog, context, parameters)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The json and jsonb families do not cross-convert. Only direct columns and casts have a
/// firmly known type; extraction results and other expressions are treated as unknown.
fn json_element_family(
    function: &crate::sql::ast::FunctionCall,
    json: table_sources::JsonElementSource,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let Some(argument) = function.args.first() else {
        return Ok(());
    };
    document_family(argument, json.binary, &json.function_name(), types)
}

/// The document argument of `json[b]_to_record[set]` / `json[b]_populate_record[set]`.
fn record_document_family(
    function: &crate::sql::ast::FunctionCall,
    record: table_sources::RecordSource,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let Some(argument) = function.args.get(record.document_index()) else {
        return Ok(());
    };
    document_family(argument, record.binary, &record.function_name(), types)
}

fn document_family(
    argument: &Expr,
    binary: bool,
    function_name: &str,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let known = match argument {
        Expr::Column(_) => types.expression_type(argument),
        Expr::Cast { data_type, .. } => Some(data_type.clone()),
        _ => None,
    };
    match known {
        None | Some(DataType::Null) => Ok(()),
        Some(DataType::Json) if !binary => Ok(()),
        Some(DataType::Jsonb) if binary => Ok(()),
        Some(_) => Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "42883",
            format!("function {function_name}(...) does not exist"),
        ))),
    }
}

fn source(
    source: &mut QuerySource,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
) -> Result<(), CassieError> {
    match source {
        QuerySource::Aliased { source: inner, .. }
        | QuerySource::TableSample { source: inner, .. } => {
            self::source(inner, types, catalog, context, parameters)?;
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            self::source(left, types, catalog, context, parameters)?;
            self::source(right, types, catalog, context, parameters)?;
            expression(on, types, catalog, context, parameters)?;
        }
        QuerySource::Subquery {
            select, lateral, ..
        } => select_inputs(
            select,
            catalog,
            context,
            parameters,
            types.cte_schemas(),
            lateral.then_some(types),
            types.untyped,
        )?,
        QuerySource::TableFunction { function, .. } => {
            function_arguments(function, types, catalog, context, parameters)?;
            for call in &mut function.args {
                if let Expr::Function(call) = call {
                    series_constants(call, types)?;
                }
            }
            if let Some(json) = table_sources::json_element_source(&function.name) {
                json_element_family(function, json, types)?;
            }
            if let Some(record) = table_sources::record_source(&function.name) {
                record_document_family(function, record, types)?;
            }
            if has_prefix_operator(function) || table_sources::is_generated(&function.name) {
                for argument in &mut function.args {
                    super::boolean_contexts::validate_value(
                        argument, types, None, catalog, context,
                    )?;
                }
            }
            let signature = if table_sources::is_series(&function.name) {
                Some(crate::sql::series_signature::resolve(
                    function,
                    |argument| types.expression_type(argument),
                )?)
            } else {
                None
            };
            for (index, argument) in function.args.iter_mut().enumerate() {
                if let Some(signature) = &signature {
                    cast_input(argument, &signature.inputs[index], types);
                } else if table_sources::is_partition_ancestors(&function.name) {
                    super::oid_arguments::coerce(
                        &function.name,
                        argument,
                        crate::types::ObjectIdKind::RegClass,
                        types,
                    )?;
                } else if table_sources::is_unnest(&function.name) {
                    if let Some(kind @ DataType::Array(_)) = types.expression_type(argument) {
                        cast_input(argument, &kind, types);
                    }
                }
            }
        }
        QuerySource::Values { rows } => {
            for expr in rows.iter_mut().flatten() {
                expression(expr, types, catalog, context, parameters)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn expression(
    expr: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
) -> Result<(), CassieError> {
    if let Expr::Cast {
        expr: child,
        data_type: target,
        ..
    } = expr
    {
        if let Expr::Function(function) = child.as_mut() {
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION)
            {
                return typed_function_arguments(
                    function,
                    types,
                    catalog,
                    context,
                    parameters,
                    Some(target),
                );
            }
        }
    }
    if let Some(statement) = expr.subquery_statement_mut() {
        statement_with_outer(
            statement,
            catalog,
            context,
            parameters,
            types.cte_schemas(),
            Some(types),
            types.untyped,
        )?;
    }
    super::catalog_vectors::convert(expr, types);
    if let Expr::Function(function) = expr {
        return function_arguments(function, types, catalog, context, parameters);
    }
    expr.try_visit_children_mut(|child| expression(child, types, catalog, context, parameters))?;
    if let Expr::Binary { left, op, right } = expr {
        super::character_comparison::qualify_arrays(op, left, right, types);
    }
    Ok(())
}

fn function_arguments(
    function: &mut FunctionCall,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
) -> Result<(), CassieError> {
    super::catalog_vectors::convert_argument(function, types);
    typed_function_arguments(function, types, catalog, context, parameters, None)?;
    super::character_comparison::qualify_search(function, types);
    Ok(())
}

fn typed_function_arguments(
    function: &mut FunctionCall,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    parameters: &[i32],
    cast_type: Option<&DataType>,
) -> Result<(), CassieError> {
    let array_type = cast_type.filter(|target| matches!(target, DataType::Array(_)));
    let constructor = function
        .name
        .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION);
    if constructor && function.args.is_empty() && array_type.is_none() {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P18",
            "cannot determine type of empty array",
        )
        .into());
    }
    let mut common = DataType::Null;
    if constructor {
        let usage = if cast_type.is_some_and(is_character) {
            common_element::Use::Text
        } else {
            common_element::Use::Elements
        };
        common = constructed_element(&function.args, usage, types)?.ok_or_else(|| {
            cassie_runtime::DiagnosticError::new("42804", "ARRAY types cannot be matched")
        })?;
    }
    for argument in function.expressions_mut() {
        if constructor && array_type.is_some() {
            if let Expr::Function(child) = argument {
                if child
                    .name
                    .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION)
                {
                    typed_function_arguments(
                        child, types, catalog, context, parameters, array_type,
                    )?;
                    continue;
                }
            }
        }
        expression(argument, types, catalog, context, parameters)?;
        if constructor && !is_kept(argument, &common, cast_type, types) {
            cast_input(argument, &common, types);
        }
    }
    Ok(())
}

/// The common type of the elements of `ARRAY[...]`. Where text can stand for a type
/// that is not known, the elements of other types tell it.
fn constructed_element(
    elements: &[Expr],
    usage: common_element::Use,
    types: &ResultTypes,
) -> Result<Option<DataType>, CassieError> {
    let type_of = |element: &Expr| {
        // An element that keeps its value does not tell the type of the others.
        if types.untyped.keeps_beside && is_untyped(element, types) {
            return DataType::Null;
        }
        types.expression_type(element).unwrap_or(DataType::Null)
    };
    common_element::of(elements, usage, |element| {
        Ok::<_, CassieError>(type_of(element))
    })
}

/// Whether an element stays as it is, because its type is not known and [`Untyped`]
/// does not ask for a cast. `cast_type` is what the array is cast to.
fn is_kept(
    element: &Expr,
    common: &DataType,
    cast_type: Option<&DataType>,
    types: &ResultTypes,
) -> bool {
    if !is_untyped(element, types) {
        return false;
    }
    if *innermost(common) != DataType::Text {
        return types.untyped.keeps_beside;
    }
    let is_text = cast_type.is_some_and(|target| is_character(innermost(target)));
    if types.untyped.keeps_alone && !is_text {
        return true;
    }
    // What a calculation gives is cast to text with the array.
    types.untyped.keeps_beside
        && types
            .expression_type(element)
            .is_some_and(|kind| !matches!(kind, DataType::Null | DataType::Text))
}

/// A subquery or derived column with a concrete text type participates in the
/// common type like any other known operand.
fn is_untyped(element: &Expr, types: &ResultTypes) -> bool {
    !matches!(element, Expr::Null | Expr::StringLiteral(_))
        && matches!(types.expression_type(element), None | Some(DataType::Null))
}

/// Whether an expression is an array that is constructed, also when it is cast.
fn is_constructed(expr: &Expr) -> bool {
    match expr {
        Expr::Cast { expr, .. } => is_constructed(expr),
        Expr::Function(function) => function
            .name
            .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION),
        _ => false,
    }
}

fn innermost(kind: &DataType) -> &DataType {
    match kind {
        DataType::Array(element) => innermost(element),
        kind => kind,
    }
}

pub(super) fn cast_input(expr: &mut Expr, target: &DataType, types: &ResultTypes) {
    if matches!(expr,Expr::Cast { data_type,.. } if data_type == target) {
        return;
    }
    let source_type = types.expression_type(expr);
    let original = std::mem::replace(expr, Expr::Null);
    *expr = Expr::Cast {
        expr: Box::new(original),
        data_type: target.clone(),
        source_type,
        identity: CastIdentity::Scalar,
    };
}

fn expression_needed(expr: &Expr) -> bool {
    super::catalog_vectors::are_read(expr) || expr.any_descendant_or_self(&mut|expr| {
        matches!(expr,Expr::Function(function) if function.name.eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION))
            || matches!(expr,Expr::Subquery(subquery) if matches!(subquery.kind,crate::sql::ast::SubqueryKind::Array))
            || expr.subquery_statement().is_some_and(statement_needed)
    })
}
fn statement_needed(statement: &ParsedStatement) -> bool {
    match &statement.statement {
        QueryStatement::Select(select) => needed(select),
        QueryStatement::Explain(explain) => statement_needed(&explain.statement),
        write => writes::needed(write),
    }
}
fn cte_needed(cte: &CommonTableExpression) -> bool {
    match &cte.query {
        CteQuery::Simple(statement) => statement_needed(statement),
        CteQuery::Recursive {
            base, recursive, ..
        } => statement_needed(base) || statement_needed(recursive),
    }
}
fn item_needed(item: &SelectItem) -> bool {
    match item {
        SelectItem::Expr { expr, .. } => expression_needed(expr),
        SelectItem::Function { function, .. } => {
            function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION)
                || function.expressions().any(expression_needed)
        }
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(expression_needed),
        _ => false,
    }
}
/// Whether a query has an array to bind, apart from its `WITH` queries that write.
fn needed(select: &SelectStatement) -> bool {
    source_needed(&select.source)
        || select
            .ctes
            .iter()
            .any(|cte| !cte_is_modifying(cte) && cte_needed(cte))
        || select.set.as_ref().is_some_and(|set| needed(&set.right))
        || select.projection.iter().any(item_needed)
        || select
            .filter
            .iter()
            .chain(&select.having)
            .chain(&select.group_by)
            .chain(&select.distinct_on)
            .chain(select.order.iter().map(|order| &order.expr))
            .any(expression_needed)
}
/// Gives the arguments of a `generate_series` in a select list the types of the
/// overload that they choose.
fn series_constants(
    function: &mut crate::sql::ast::FunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if !has_series_constant(function) {
        return Ok(());
    }
    let signature = crate::sql::series_signature::resolve(function, |argument| {
        types.expression_type(argument)
    })?;
    for (argument, target) in function.args.iter_mut().zip(&signature.inputs) {
        cast_input(argument, target, types);
    }
    Ok(())
}

/// Whether `function` is a `generate_series` with a quoted argument.
fn has_series_constant(function: &crate::sql::ast::FunctionCall) -> bool {
    table_sources::is_series(&function.name)
        && function
            .args
            .iter()
            .any(|argument| matches!(argument, Expr::StringLiteral(_)))
}

/// Whether an argument has a sign or another prefix operator, which works only
/// with the type of its operand.
fn has_prefix_operator(function: &crate::sql::ast::FunctionCall) -> bool {
    function.args.iter().any(|argument| {
        argument.any_descendant_or_self(&mut |expr| matches!(expr, Expr::UnaryNumeric { .. }))
    })
}
fn source_needed(source: &QuerySource) -> bool {
    match source {
        QuerySource::TableFunction { function, .. } => table_sources::is_generated(&function.name)
            || has_prefix_operator(function)
            || has_series_constant(function)
            || function.args.iter().any(
                |argument| matches!(argument, Expr::Function(call) if has_series_constant(call)),
            ),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_needed(source)
        }
        QuerySource::Join {
            left, right, on, ..
        } => source_needed(left) || source_needed(right) || super::catalog_vectors::are_read(on),
        QuerySource::Subquery { select, .. } => needed(select),
        QuerySource::Values { rows } => rows.iter().flatten().any(expression_needed),
        _ => false,
    }
}
