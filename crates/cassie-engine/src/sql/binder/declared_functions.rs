//! Preserve declared function identities before builtin evaluation and folding.
use super::super::coalesce_results::ResultTypes;
use crate::sql::ast::{Expr, FunctionCall, SelectItem, SelectStatement, WindowFunctionCall};
use crate::sql::functions::{self, FunctionInputSignature};
use crate::types::DataType;

pub(super) fn coerce_input_literals(function: &mut FunctionCall) {
    // A two-argument substring with an unknown pattern selects the text
    // overload. The positional signature describes only the integer form.
    if function
        .name
        .rsplit('.')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("substring"))
        && matches!(function.args.as_slice(), [_, Expr::StringLiteral(_)])
    {
        return;
    }
    let Some(metadata) = functions::function(&function.name) else {
        return;
    };
    if matches!(
        metadata.id,
        functions::FunctionId::PgSizePretty
            | functions::FunctionId::PgCharToEncoding
            | functions::FunctionId::Power
    ) {
        return;
    }
    if let (functions::FunctionId::Abs, [argument @ Expr::StringLiteral(_)]) =
        (metadata.id, function.args.as_mut_slice())
    {
        // The preferred type of the numbers.
        cast_unknown(argument, DataType::Float);
        return;
    }
    let Some(signature) = functions::input_signature(metadata.id) else {
        return;
    };
    for (index, argument) in function.args.iter_mut().enumerate() {
        if !matches!(argument, Expr::StringLiteral(_)) {
            continue;
        }
        let Some(data_type) = signature
            .argument_oid(index)
            .and_then(super::super::parameter_data_type_for_oid)
        else {
            continue;
        };
        if matches!(
            data_type,
            DataType::Text | DataType::Varchar { .. } | DataType::Name
        ) {
            continue;
        }
        let value = std::mem::replace(argument, Expr::Null);
        *argument = Expr::Cast {
            expr: Box::new(value),
            data_type,
            source_type: Some(DataType::Text),
            identity: crate::sql::ast::CastIdentity::Scalar,
        };
    }
}

pub(super) fn coerce_window_input_literals(function: &mut WindowFunctionCall, types: &ResultTypes) {
    let name = function.name.to_ascii_lowercase();
    let offset = match name.as_str() {
        "lag" | "lead" | "nth_value" => Some(1),
        "ntile" => Some(0),
        _ => None,
    };
    if let Some(offset) = offset {
        if matches!(function.args.get(offset), Some(Expr::StringLiteral(_))) {
            cast_unknown(&mut function.args[offset], DataType::Int);
        }
    }
    if matches!(name.as_str(), "lag" | "lead")
        && matches!(function.args.get(2), Some(Expr::StringLiteral(_)))
    {
        if let Some(data_type) = function
            .args
            .first()
            .and_then(|argument| types.expression_type(argument))
        {
            // The constant is not cut off at the length that the column declares.
            let data_type = match data_type {
                DataType::Varchar { .. } => DataType::Varchar { length: None },
                other => other,
            };
            cast_unknown(&mut function.args[2], data_type);
        }
    }
}

fn cast_unknown(argument: &mut Expr, data_type: DataType) {
    let value = std::mem::replace(argument, Expr::Null);
    *argument = Expr::Cast {
        expr: Box::new(value),
        data_type,
        source_type: Some(DataType::Text),
        identity: crate::sql::ast::CastIdentity::Scalar,
    };
}

/// Resolves a call of a declared routine by its argument types: a routine that
/// cannot take them leaves the call to the builtin of the same shape.
///
/// # Errors
/// Returns `42883` when neither takes the arguments.
pub(super) fn validate_argument_types(
    function: &mut FunctionCall,
    types: &ResultTypes,
) -> Result<(), cassie_runtime::CassieError> {
    let refused = types
        .declared_function(&function.name)
        .filter(|declaration| {
            declaration.args.len() == function.args.len()
                && !functions::has_distinct_builtin_arity(
                    &function.name,
                    function.args.len(),
                    declaration.args.len(),
                )
        })
        .is_some_and(|declaration| refuses_arguments(function, declaration, types));
    if !refused {
        return Ok(());
    }
    if functions::math::is_bucket_range_call(&function.name, function.args.len()) {
        BUILTIN_WIDTH_BUCKET.clone_into(&mut function.name);
        return Ok(());
    }
    Err(super::boolean_aggregates::undefined_function(
        function, types,
    ))
}

const BUILTIN_WIDTH_BUCKET: &str = "pg_catalog.width_bucket";

/// Whether a typed argument has no implicit conversion to its declared type.
/// A quoted value and `NULL` take any type.
fn refuses_arguments(
    function: &FunctionCall,
    declaration: &crate::catalog::FunctionMeta,
    types: &ResultTypes,
) -> bool {
    function
        .args
        .iter()
        .zip(&declaration.args)
        .any(|(argument, parameter)| {
            !matches!(argument, Expr::StringLiteral(_) | Expr::Null)
                && types.expression_type(argument).is_some_and(|kind| {
                    kind != DataType::Null
                        && !super::known_signatures::accepts_argument(&kind, &parameter.data_type)
                })
        })
}

/// The builtin that a call selects although a routine with its name and arity is
/// declared, because that routine does not take the arguments.
fn preferred_builtin(function: &FunctionCall, types: &ResultTypes) -> Option<&'static str> {
    let declared = types.declared_function(&function.name)?;
    if function.name.eq_ignore_ascii_case("lower") {
        let text_argument = matches!(function.args.as_slice(), [argument] if matches!(argument, Expr::StringLiteral(_) | Expr::Null)
            || types.expression_type(argument).is_some_and(|kind| super::super::assignment_casts::character_type(&kind)));
        let other_routine = matches!(declared.args.as_slice(), [arg] if !super::super::assignment_casts::character_type(&arg.data_type));
        return (text_argument && other_routine).then_some("pg_catalog.lower");
    }
    (functions::math::is_bucket_range_call(&function.name, function.args.len())
        && refuses_arguments(function, declared, types))
    .then_some(BUILTIN_WIDTH_BUCKET)
}

pub(super) fn needs_qualification(select: &SelectStatement) -> bool {
    let contains = |expression: &Expr| {
        expression.any_descendant_or_self(&mut |expression| {
            matches!(expression, Expr::Function(function) if needs_function_qualification(function))
        })
    };
    select.projection.iter().any(|item| match item {
        SelectItem::Function { function, .. } => {
            needs_function_qualification(function) || function.expressions().any(contains)
        }
        SelectItem::Expr { expr, .. } => contains(expr),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .any(contains),
        SelectItem::Column { .. } | SelectItem::Wildcard => false,
    }) || select
        .filter
        .iter()
        .chain(&select.having)
        .chain(&select.group_by)
        .chain(&select.distinct_on)
        .chain(select.order.iter().map(|order| &order.expr))
        .chain(&select.limit)
        .chain(&select.offset)
        .any(contains)
}

pub(super) fn qualify_declared(select: &mut SelectStatement, types: &ResultTypes) {
    for item in &mut select.projection {
        match item {
            SelectItem::Function { function, alias } => {
                qualify_function(function, types, Some(alias));
            }
            SelectItem::Expr { expr, .. } => qualify_expression(expr, types),
            SelectItem::WindowFunction { function, .. } => {
                for expression in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    qualify_expression(expression, types);
                }
            }
            SelectItem::Column { .. } | SelectItem::Wildcard => {}
        }
    }
    for expression in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        qualify_expression(expression, types);
    }
}

fn qualify_function(
    function: &mut FunctionCall,
    types: &ResultTypes,
    alias: Option<&mut Option<String>>,
) {
    if needs_function_qualification(function)
        && types
            .declared_function(&function.name)
            .is_some_and(|metadata| {
                !functions::has_distinct_builtin_arity(
                    &function.name,
                    function.args.len(),
                    metadata.args.len(),
                )
            })
    {
        if let Some(identity) = types.declared_function_identity(&function.name) {
            let identity = preferred_builtin(function, types).unwrap_or(identity);
            let previous = std::mem::replace(&mut function.name, identity.to_owned());
            if let Some(alias @ None) = alias {
                *alias = Some(previous);
            }
        }
    }
    for argument in function.expressions_mut() {
        qualify_expression(argument, types);
    }
}

fn qualify_expression(expression: &mut Expr, types: &ResultTypes) {
    match expression {
        Expr::Function(function) => qualify_function(function, types, None),
        Expr::RowCompare(comparison) => comparison
            .left
            .iter_mut()
            .chain(&mut comparison.right)
            .for_each(|field| qualify_expression(field, types)),
        Expr::ArraySubscript { array, subscripts } => {
            qualify_expression(array, types);
            for subscript in subscripts {
                match subscript {
                    crate::sql::ast::ArraySubscript::Index(index) => {
                        qualify_expression(index, types);
                    }
                    crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                        for bound in lower.iter_mut().chain(upper) {
                            qualify_expression(bound, types);
                        }
                    }
                }
            }
        }
        Expr::Binary { left, right, .. } => {
            qualify_expression(left, types);
            qualify_expression(right, types);
        }
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            if let Some(operand) = operand {
                qualify_expression(operand, types);
            }
            for (condition, value) in branches {
                qualify_expression(condition, types);
                qualify_expression(value, types);
            }
            if let Some(value) = else_expr {
                qualify_expression(value, types);
            }
        }
        Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::UnaryNumeric { expr, .. }
        | Expr::IntegerNegate { expr, .. }
        | Expr::Not { expr }
        | Expr::IsNull { expr, .. }
        | Expr::TruthTest { expr, .. } => {
            qualify_expression(expr, types);
        }
        Expr::InList { expr, values, .. } => {
            qualify_expression(expr, types);
            for value in values {
                qualify_expression(value, types);
            }
        }
        Expr::Between {
            expr, low, high, ..
        }
        | Expr::Like {
            expr,
            pattern: low,
            escape: high,
            ..
        } => {
            qualify_expression(expr, types);
            qualify_expression(low, types);
            qualify_expression(high, types);
        }
        Expr::Subquery(subquery) => {
            for operand in subquery.operands_mut() {
                qualify_expression(operand, types);
            }
        }
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::Null
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Exists(_) => {}
    }
}

fn needs_function_qualification(function: &FunctionCall) -> bool {
    functions::function(&function.name).is_some_and(|metadata| {
        functions::is_bytea_function(metadata.id)
            || metadata.id == functions::FunctionId::Lower
            || metadata.id == functions::FunctionId::Power
            || metadata.id == functions::FunctionId::Math(functions::MathFunction::WidthBucket)
            || matches!(metadata.id, functions::FunctionId::Json(_))
            || matches!(
                functions::input_signature(metadata.id),
                Some(FunctionInputSignature::Boolean | FunctionInputSignature::BitwiseInteger)
            )
    })
}
