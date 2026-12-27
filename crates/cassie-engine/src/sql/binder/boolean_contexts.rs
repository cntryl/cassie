#[path = "nested_catalog_sources.rs"]
mod nested_catalog_sources;
pub(super) use nested_catalog_sources::{
    resolve_nested_cte_sources, resolve_nested_source, resolve_nested_sources,
    retain_resolved_relations,
};
#[path = "null_safe_comparison.rs"]
mod null_safe_comparison;
#[path = "predicate_operands.rs"]
mod predicate_operands;
use predicate_operands::{validate_like_expression, validate_truth_operand};

use super::coalesce_results::ResultTypes;
use super::{
    BinaryOp, BindingContext, Catalog, DataType, Expr, QuerySource, SelectItem, SelectStatement,
};
use cassie_runtime::CassieError;

#[path = "boolean_aggregates.rs"]
mod boolean_aggregates;
#[path = "boolean_cast_source.rs"]
mod cast_source;
use cast_source::cast_source_type;
#[path = "catalog_oid_operands.rs"]
mod catalog_oid_operands;
#[path = "decimal_literals.rs"]
mod decimal_literals;
#[path = "declared_functions.rs"]
mod declared_functions;
#[path = "boolean_operand_checks.rs"]
mod operand_checks;
use operand_checks::{
    validate_between_expression, validate_collation_pair, validate_concatenation_comparison,
};
#[path = "builtin_signatures.rs"]
mod builtin_signatures;
#[path = "comparison_operands.rs"]
mod comparison_operands;
#[path = "enum_operands.rs"]
mod enum_operands;
#[path = "known_casts.rs"]
mod known_casts;
#[path = "known_signatures.rs"]
pub(super) mod known_signatures;
pub(super) use enum_operands::type_support_arguments;
#[path = "math_signatures.rs"]
mod math_signatures;
#[path = "row_predicates.rs"]
mod row_predicates;
#[path = "temporal_signatures.rs"]
mod temporal_signatures;

pub(super) fn validate_boolean_aggregate(
    function: &mut crate::sql::ast::FunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    declared_functions::validate_argument_types(function, types)?;
    if let Some(target) = crate::sql::functions::function(&function.name)
        .and_then(|m| crate::sql::functions::catalog_oid_input(m.id))
    {
        if let [argument] = function.args.as_mut_slice() {
            super::oid_arguments::coerce(&function.name, argument, target, types)?;
        }
    }
    super::json_functions::qualify(function, types)?;
    super::bytea_functions::qualify(function, types)?;
    math_signatures::validate(function, types)?;
    temporal_signatures::validate(function, types)?;
    super::graph_key_part::validate_reference_arguments(function, types)?;
    if let Some(metadata) =
        crate::sql::functions::function(&function.name).filter(|metadata| metadata.is_aggregate)
    {
        for argument in &function.args {
            if matches!(argument, Expr::StringLiteral(_))
                || matches!(argument, Expr::Column(name) if name == "*")
            {
                continue;
            }
            if let Some(data_type) = types.expression_type(argument) {
                if !crate::sql::functions::aggregate_accepts_input(metadata.id, &data_type) {
                    return Err(boolean_aggregates::undefined_function(function, types));
                }
                if function.is_distinct()
                    && !crate::sql::functions::has_distinct_equality(&data_type)
                {
                    return Err(CassieError::Execution(format!(
                        "could not identify an equality operator for type {}",
                        boolean_aggregates::type_name(&data_type)
                    )));
                }
            }
        }
        validate_hypothetical_set_arguments(function, metadata.id, types)?;
    }
    validate_function_modifiers(function, types)?;
    boolean_aggregates::validate(function, types)
}

fn validate_function_modifiers(
    function: &mut crate::sql::ast::FunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if !function.has_modifiers() {
        return Ok(());
    }
    if !crate::sql::functions::is_aggregate_function(&function.name) {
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
                function.name.to_ascii_lowercase()
            )));
        }
    }
    if let Some(filter) = &mut function.filter {
        if let Expr::StringLiteral(input) = filter.as_ref() {
            let value = crate::types::boolean::parse_text(input).ok_or_else(|| {
                CassieError::Execution(format!("invalid input syntax for type boolean: {input:?}"))
            })?;
            **filter = Expr::BoolLiteral(value);
        }
        if let Some(data_type) = types.expression_type(filter) {
            if !matches!(data_type, DataType::Boolean | DataType::Null) {
                return Err(CassieError::Execution(format!(
                    "argument of FILTER must be type boolean, not type {}",
                    boolean_aggregates::type_name(&data_type)
                )));
            }
        }
    }
    if function.is_distinct()
        && function.order_by.iter().any(|order| {
            !function
                .args
                .iter()
                .any(|argument| argument.structurally_eq(&order.expr))
        })
    {
        return Err(CassieError::Execution(
            "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"
                .into(),
        ));
    }
    Ok(())
}

fn validate_hypothetical_set_arguments(
    function: &crate::sql::ast::FunctionCall,
    id: crate::sql::functions::FunctionId,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if !matches!(
        id,
        crate::sql::functions::FunctionId::Rank
            | crate::sql::functions::FunctionId::DenseRank
            | crate::sql::functions::FunctionId::PercentRank
            | crate::sql::functions::FunctionId::CumeDist
    ) {
        return Ok(());
    }
    for (argument, order) in function.args.iter().zip(&function.order_by) {
        let Some(argument_type) = types.expression_type(argument) else {
            continue;
        };
        let Some(order_type) = types.expression_type(&order.expr) else {
            continue;
        };
        if matches!(argument_type, DataType::Null)
            || matches!(order_type, DataType::Null)
            || argument_type == order_type
        {
            continue;
        }
        return Err(CassieError::Execution(format!(
            "ordered-set aggregate {} direct argument type {} does not match ORDER BY type {}",
            function.name.to_ascii_lowercase(),
            argument_type.type_name(),
            order_type.type_name()
        )));
    }
    Ok(())
}

pub(super) fn qualify_declared_boolean_functions(
    select: &mut SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if !declared_functions::needs_qualification(select) {
        return Ok(());
    }
    let types = ResultTypes::for_source(&select.source, &select.ctes, catalog, context)?;
    declared_functions::qualify_declared(select, &types);
    Ok(())
}

pub(super) fn validate_select(
    select: &mut SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
    outer: &super::CteScope,
) -> Result<(), CassieError> {
    let types = ResultTypes::for_cte_scope(&select.source, &select.ctes, catalog, context, outer)?;
    validate_select_with_types(select, &types, catalog, context)
}

pub(super) fn validate_select_with_types(
    select: &mut SelectStatement,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    declared_functions::qualify_declared(select, types);
    if let Some(filter) = &mut select.filter {
        require_boolean(filter, types, "WHERE")?;
    }
    if let Some(having) = &mut select.having {
        require_boolean(having, types, "HAVING")?;
    }
    validate_source_predicates(&mut select.source, types, catalog, context)?;
    for item in &mut select.projection {
        super::function_casts::lower_item(item, types)?;
        match item {
            SelectItem::Expr { expr, .. } => validate_expression(expr, types, catalog, context)?,
            SelectItem::Function { function, .. } => {
                known_signatures::require(function, types)?;
                declared_functions::coerce_input_literals(function);
                super::typed_constants::rewrite_arguments(function, types, catalog)?;
                for argument in function.expressions_mut() {
                    validate_expression(argument, types, catalog, context)?;
                }
                let changed = super::power_coercion::function(function, types);
                for (argument, changed) in function.args.iter_mut().zip(changed) {
                    if changed {
                        validate_expression(argument, types, catalog, context)?;
                    }
                }
                super::coalesce_coercion::coerce_function(function, types);
                validate_boolean_aggregate(function, types)?;
            }
            SelectItem::WindowFunction { function, .. } => {
                declared_functions::coerce_window_input_literals(function, types);
                for expression in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    validate_expression(expression, types, catalog, context)?;
                }
                super::window_aggregates::validate(function, types)?;
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
        preserve_projected_abs_width(item, types);
        super::conditional_types::validate_item(item, types)?;
    }
    for expression in select
        .filter
        .iter_mut()
        .chain(&mut select.distinct_on)
        .chain(&mut select.group_by)
        .chain(&mut select.having)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
    {
        validate_expression(expression, types, catalog, context)?;
        super::conditional_types::validate_expression(expression, types)?;
    }
    for cte in &mut select.ctes {
        match &mut cte.query {
            super::CteQuery::Simple(statement) => {
                validate_nested_statement(statement, types, false, catalog, context)?;
            }
            super::CteQuery::Recursive {
                base, recursive, ..
            } => {
                validate_nested_statement(base, types, false, catalog, context)?;
                validate_nested_statement(recursive, types, false, catalog, context)?;
            }
        }
    }
    if let Some(set) = &mut select.set {
        let nested = ResultTypes::for_scope_with_parent(
            &set.right.source,
            &set.right.ctes,
            catalog,
            context,
            types,
            types.parameter_types(),
        )?
        .with_resolved_coalesce_domains(types.resolved_coalesce_domains());
        validate_select_with_types(&mut set.right, &nested, catalog, context)?;
    }
    Ok(())
}

fn validate_source_predicates(
    source: &mut QuerySource,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Values { rows } => {
            super::values::coerce_with_controls(
                rows,
                types.functions(),
                types.parameter_types(),
                types.controls(),
            )?;
            for expr in rows.iter_mut().flatten() {
                validate_expression(expr, types, catalog, context)?;
            }
        }

        QuerySource::Aliased { source, .. } => {
            validate_source_predicates(source, types, catalog, context)?;
        }
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            validate_expression(rate, types, catalog, context)?;
            if let Some(seed) = repeatable {
                validate_expression(seed, types, catalog, context)?;
            }
            validate_source_predicates(source, types, catalog, context)?;
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            require_boolean(on, types, "JOIN ON")?;
            validate_expression(on, types, catalog, context)?;
            super::conditional_types::validate_expression(on, types)?;
            validate_source_predicates(left, types, catalog, context)?;
            validate_source_predicates(right, types, catalog, context)?;
        }
        QuerySource::Subquery {
            select, lateral, ..
        } => {
            let inner = ResultTypes::for_scope_with_parent(
                &select.source,
                &select.ctes,
                catalog,
                context,
                types,
                types.parameter_types(),
            )?
            .with_resolved_coalesce_domains(types.resolved_coalesce_domains());
            let inner = if *lateral {
                inner.with_outer_fields(types)
            } else {
                inner
            };
            validate_select_with_types(select, &inner, catalog, context)?;
        }
        QuerySource::TableFunction { function, .. } => {
            let graph_source =
                crate::sql::functions::graph_types::is_table_function(&function.name)
                    || crate::sql::functions::graph_weighted::is_weighted_paths(&function.name);
            for argument in function.expressions_mut() {
                if graph_source || super::graph_key_part::contains_graph_function(argument) {
                    validate_expression(argument, types, catalog, context)?;
                }
            }
        }
        QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => {}
    }
    Ok(())
}

fn require_boolean(expr: &mut Expr, types: &ResultTypes, context: &str) -> Result<(), CassieError> {
    if let Expr::StringLiteral(text) = expr {
        match crate::types::boolean::parse_text(text) {
            Some(value) => *expr = Expr::BoolLiteral(value),
            None => {
                return Err(CassieError::Planner(format!(
                    "invalid input syntax for type boolean: {text:?}"
                )));
            }
        }
    }
    // An unknown network operand takes its peer's type before the result
    // can be classified as a Boolean containment test or an integer shift.
    if let Expr::Binary { left, op, right } = expr {
        super::network_literals::qualify(op, left, right, types);
    }
    match types.expression_type(expr) {
        Some(DataType::Boolean | DataType::Null) | None => Ok(()),
        Some(data_type) => Err(CassieError::Planner(format!(
            "{context} expression must have BOOLEAN type (found {data_type:?})"
        ))),
    }
}

pub(super) fn validate_predicate(
    expr: &mut Expr,
    types: &ResultTypes,
    label: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    require_boolean(expr, types, label)?;
    validate_expression(expr, types, catalog, context)?;
    super::conditional_types::validate_expression(expr, types)?;
    Ok(())
}

/// Validates an expression that is assigned to a column of `expected` and casts
/// it where the assignment converts it.
pub(super) fn validate_value(
    expr: &mut Expr,
    types: &ResultTypes,
    expected: Option<&DataType>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if let Some(expected) = expected {
        super::unknown_coercion::assignment(expr, expected, types);
    }
    validate_selected_value(expr, types, expected, catalog, context)?;
    if let Some(expected) = expected {
        super::array_assignment::assignment(expr, types, expected)?;
        super::text_assignment::assignment(expr, types, expected);
    }
    Ok(())
}

/// [`validate_value`] for a value that a query of `INSERT` selects. It keeps
/// its type, which the query may sort by.
pub(super) fn validate_selected_value(
    expr: &mut Expr,
    types: &ResultTypes,
    expected: Option<&DataType>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if let (Some(expected), Some(source)) = (expected, types.expression_type(expr)) {
        // A parameter of the embedded API is a string without a declared type.
        // The write reads it as the text of the column's type, or refuses it.
        let is_text_parameter = matches!(expr, Expr::Param(_)) && source == DataType::Text;
        if source != DataType::Null
            && !matches!(expr, Expr::StringLiteral(_))
            && !is_text_parameter
            && !super::assignment_casts::assignable(&source, expected)
        {
            // An operator that does not exist gives no type to assign.
            validate_expression(expr, types, catalog, context)?;
            return Err(super::unknown_coercion::assignment_type_error(
                expected, &source,
            ));
        }
    }
    super::outer_refs::untyped_nulls::validate_assignment(
        expr,
        types,
        expected,
        (catalog, context),
    )?;
    if expected == Some(&DataType::Boolean) {
        require_boolean(expr, types, "Boolean assignment")?;
    }
    enum_operands::validate_assignment(expr, types, expected)?;
    validate_expression(expr, types, catalog, context)?;
    super::conditional_types::validate_expression(expr, types)?;
    if let Some(expected) = expected {
        super::temporal_arrays::assignment(expr, types, expected);
    }
    Ok(())
}

fn preserve_projected_abs_width(item: &mut SelectItem, types: &ResultTypes) {
    let SelectItem::Function { function, alias } = item else {
        return;
    };
    let Some(width) = abs_result_width(function, types) else {
        return;
    };
    let function = std::mem::take(function);
    let alias = alias.take().or_else(|| {
        Some(
            function
                .name
                .rsplit('.')
                .next()
                .unwrap_or(&function.name)
                .to_ascii_lowercase(),
        )
    });
    *item = SelectItem::Expr {
        expr: integer_width_cast(Expr::Function(Box::new(function)), width),
        alias,
    };
}

fn abs_result_width(
    function: &crate::sql::ast::FunctionCall,
    types: &ResultTypes,
) -> Option<crate::types::IntegerWidth> {
    let is_builtin_abs = function.args.len() == 1
        && crate::sql::functions::function(&function.name)
            .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::Abs);
    is_builtin_abs
        .then(|| types.expression_type(&function.args[0]))
        .flatten()
        .and_then(|data_type| crate::types::IntegerWidth::from_data_type(&data_type))
}

fn integer_width_cast(expr: Expr, width: crate::types::IntegerWidth) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        data_type: width.data_type(),
        source_type: None,
        identity: crate::sql::ast::CastIdentity::Scalar,
    }
}

fn validate_function_expression(
    function: &mut crate::sql::ast::FunctionCall,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
    preserve_abs_width: bool,
) -> Result<Option<crate::types::IntegerWidth>, CassieError> {
    known_signatures::require(function, types)?;
    declared_functions::coerce_input_literals(function);
    for argument in function.expressions_mut() {
        validate_expression(argument, types, catalog, context)?;
    }
    let changed = super::power_coercion::function(function, types);
    for (argument, changed) in function.args.iter_mut().zip(changed) {
        if changed {
            validate_expression(argument, types, catalog, context)?;
        }
    }
    super::coalesce_coercion::coerce_function(function, types);
    enum_operands::type_support_arguments(function, types);
    validate_boolean_aggregate(function, types)?;
    Ok(preserve_abs_width
        .then(|| abs_result_width(function, types))
        .flatten())
}

fn validate_expression(
    expr: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    super::function_casts::lower_expression(expr, types)?;
    super::catalog_vectors::convert(expr, types);
    super::typed_constants::rewrite(expr, types, catalog)?;
    match expr {
        Expr::RowCompare(comparison) => {
            for field in comparison.left.iter_mut().chain(&mut comparison.right) {
                validate_expression(field, types, catalog, context)?;
            }
            row_predicates::qualify(comparison, types)?;
        }
        Expr::Binary {
            left,
            op: BinaryOp::And | BinaryOp::Or,
            right,
        } => validate_logical_binary(left, right, types, catalog, context)?,
        Expr::Binary { left, op, right } => {
            validate_binary(left, op, right, types, catalog, context)?;
        }
        prefix @ (Expr::Not { .. } | Expr::UnaryNumeric { .. }) => {
            validate_prefix(prefix, types, catalog, context)?;
        }
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            validate_case(operand, branches, else_expr, types, catalog, context)?;
        }
        expression @ Expr::Cast { .. } => validate_cast(expression, types, catalog, context)?,
        Expr::Collate { expr, .. } => validate_expression(expr, types, catalog, context)?,
        Expr::ArraySubscript { array, subscripts } => {
            super::array_subscripts::validate(array, subscripts, types, catalog, context)?;
            super::temporal_arrays::read_element(expr, types);
        }
        Expr::TruthTest {
            expr,
            truth,
            negated,
        } => {
            validate_truth_operand(expr, *truth, *negated, types)?;
            validate_expression(expr, types, catalog, context)?;
        }
        Expr::IntegerNegate { expr, .. } | Expr::IsNull { expr, .. } => {
            validate_expression(expr, types, catalog, context)?;
        }
        Expr::InList { expr, values, .. } => {
            validate_in_list(expr, values, types, catalog, context)?;
        }
        expression @ Expr::Like { .. } => {
            validate_like_expression(expression, types, catalog, context)?;
        }
        expression @ Expr::Between { .. } => {
            validate_between_expression(expression, types, catalog, context)?;
        }
        expression @ Expr::Function(_) => {
            let Expr::Function(function) = expression else {
                unreachable!("function expression matched above")
            };
            super::stored_definitions::check_function_call(function, catalog, context)?;
            if let Some(width) =
                validate_function_expression(function, types, catalog, context, true)?
            {
                let call = std::mem::replace(expression, Expr::Null);
                *expression = integer_width_cast(call, width);
            }
        }
        Expr::Exists(statement) => {
            validate_nested_statement(statement, types, true, catalog, context)?;
        }
        Expr::Subquery(subquery) => {
            comparison_operands::validate_sublink(subquery, types, catalog, context)?;
        }
        Expr::NumericLiteral(_)
        | Expr::Column(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => {}
    }
    Ok(())
}

fn validate_logical_binary(
    left: &mut Expr,
    right: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    require_boolean(left, types, "Boolean operator")?;
    require_boolean(right, types, "Boolean operator")?;
    validate_expression(left, types, catalog, context)?;
    validate_expression(right, types, catalog, context)
}

fn validate_binary(
    left: &mut Expr,
    op: &mut BinaryOp,
    right: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    super::unknown_coercion::numeric_operands(left, op, right, types);
    enum_operands::qualify_quantified(op, left, right, types)?;
    comparison_operands::validate_quantified(left, op, right, types)?;
    super::network_literals::qualify(op, left, right, types);
    if matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    ) {
        validate_collation_pair(left, right)?;
        null_safe_comparison::qualify(op, left, right, types)?;
        catalog_oid_operands::bind_pair(left, right, types);
        enum_operands::qualify_pair(op, left, right, types)?;
        canonicalize_boolean_pair(left, right, types)?;
        decimal_literals::narrow_pair(left, right, types);
        coerce_numeric_pair(left, right, types, catalog);
        validate_concatenation_comparison(left, right, types)?;
        comparison_operands::validate_columns(left, op, right, types)?;
    }
    validate_expression(left, types, catalog, context)?;
    validate_expression(right, types, catalog, context)?;
    if matches!(op, BinaryOp::Power) {
        let [left_changed, right_changed] = super::power_coercion::pair(left, right, types);
        if left_changed {
            validate_expression(left, types, catalog, context)?;
        }
        if right_changed {
            validate_expression(right, types, catalog, context)?;
        }
    }
    resolve_integer_operator(left, op, right, types)?;
    super::character_comparison::qualify(op, left, right, types);
    super::temporal_comparison::qualify(op, left, right, types);
    Ok(())
}

fn validate_in_list(
    expr: &mut Expr,
    values: &mut [Expr],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    validate_expression(expr, types, catalog, context)?;
    for value in values {
        canonicalize_boolean_pair(expr, value, types)?;
        enum_operands::qualify_pair(&BinaryOp::Eq, expr, value, types)?;
        decimal_literals::narrow_pair(expr, value, types);
        validate_expression(value, types, catalog, context)?;
    }
    Ok(())
}

pub(super) fn validate_expression_for_subscript(
    expression: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    validate_expression(expression, types, catalog, context)
}

fn resolve_integer_operator(
    left: &mut Expr,
    op: &mut BinaryOp,
    right: &mut Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    super::json_comparison::qualify(
        left,
        op,
        right,
        types.expression_type(left).as_ref(),
        types.expression_type(right).as_ref(),
    )?;
    super::json_extract::qualify(
        left,
        op,
        right,
        types.expression_type(left).as_ref(),
        types.expression_type(right).as_ref(),
    )?;
    super::json_containment::qualify(
        left,
        op,
        right,
        types.expression_type(left).as_ref(),
        types.expression_type(right).as_ref(),
    );
    super::string_operators::qualify(
        left,
        op,
        right,
        types.expression_type(left).as_ref(),
        types.expression_type(right).as_ref(),
    );
    // Initial binding has no parameter OIDs. Select every binary signature
    // in the concrete pass, before the executor erases those input identities.
    if !types.parameter_types().is_empty()
        || (!super::validation::expr_contains_parameters(left)
            && !super::validation::expr_contains_parameters(right))
    {
        let left_type = types.expression_type(left);
        let right_type = types.expression_type(right);
        super::integer_operators::require_arithmetic_types(
            op,
            (left, left_type.as_ref()),
            (right, right_type.as_ref()),
        )?;
        super::integer_operators::resolve(op, left_type.as_ref(), right_type.as_ref())?;
    }
    Ok(())
}

fn validate_prefix(
    prefix: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match prefix {
        Expr::Not { expr } => {
            require_boolean(expr, types, "NOT")?;
            validate_expression(expr, types, catalog, context)
        }
        Expr::UnaryNumeric { expr, .. } => {
            validate_expression(expr, types, catalog, context)?;
            let data_type = types.expression_type(expr);
            super::unary_numeric::resolve(prefix, data_type.as_ref())
        }
        _ => unreachable!("prefix matched by expression validation"),
    }
}

fn validate_cast(
    expression: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Expr::Cast {
        expr,
        data_type,
        source_type,
        identity,
    } = expression
    else {
        unreachable!("only casts reach cast validation");
    };
    if matches!(data_type, DataType::Vector(_))
        && catalog.get_extension(&context.database, "vector").is_none()
    {
        return Err(cassie_runtime::DiagnosticError::new(
            "42704",
            "type \"vector\" does not exist",
        )
        .into());
    }
    crate::sql::literal_inputs::validate_with_controls(
        expr,
        data_type,
        *identity,
        types.controls(),
    )?;
    // An explicit cast can convert individual constructor arguments. An
    // assignment already knows the array's common type, which must be
    // applied before converting its elements to the column's type.
    if source_type.is_none() {
        super::array_element_casts::push_down(expr, data_type, types);
    }
    if matches!(expr.as_ref(), Expr::NumericLiteral(_)) {
        validate_numeric_literal_cast(data_type, *identity)?;
    } else if matches!(
        expr.as_ref(),
        Expr::Function(function) if abs_result_width(function, types).is_some()
    ) {
        let Expr::Function(function) = expr.as_mut() else {
            unreachable!("ABS cast branch matched a function")
        };
        let abs_width = validate_function_expression(function, types, catalog, context, true)?;
        if let Some(width) = abs_width.filter(|width| width.data_type() != *data_type) {
            let call = std::mem::replace(expr.as_mut(), Expr::Null);
            **expr = integer_width_cast(call, width);
        }
    } else if super::temporal_arrays::element_read(expr.as_ref(), types).as_ref()
        == Some(&*data_type)
    {
        // The cast reads the element itself.
        if let Expr::ArraySubscript { array, subscripts } = expr.as_mut() {
            super::array_subscripts::validate(array, subscripts, types, catalog, context)?;
        }
    } else {
        validate_expression(expr, types, catalog, context)?;
    }
    *source_type = cast_source_type(expr, data_type, types, catalog);
    // The embedded API supplies Int64 and Float64 parameters. Preserve the
    // explicit numeric-to-Boolean cast without admitting implicit predicates.
    if *identity == crate::sql::ast::CastIdentity::Scalar {
        let source = types.expression_type(expr);
        let numeric_parameter = matches!(expr.as_ref(), Expr::Param(_))
            && *data_type == DataType::Boolean
            && matches!(source, Some(DataType::BigInt | DataType::Float));
        if !numeric_parameter {
            known_casts::require(source.as_ref(), data_type)?;
        }
    }
    Ok(())
}

pub(super) fn validate_numeric_literal_cast(
    data_type: &DataType,
    identity: crate::sql::ast::CastIdentity,
) -> Result<(), CassieError> {
    if identity != crate::sql::ast::CastIdentity::Scalar
        || !matches!(
            data_type,
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Text
                | DataType::Varchar { .. }
                | DataType::Char { .. }
                | DataType::Name
                | DataType::Extended(_)
        )
    {
        return Err(CassieError::Unsupported(
            "exact NUMERIC literal requires a supported primitive cast".into(),
        ));
    }
    Ok(())
}

fn validate_case(
    operand: &mut Option<Box<Expr>>,
    branches: &mut [(Expr, Expr)],
    else_expr: &mut Option<Box<Expr>>,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let searched = operand.is_none();
    if let Some(operand) = operand {
        validate_expression(operand, types, catalog, context)?;
    }
    for (condition, result) in branches {
        if searched {
            require_boolean(condition, types, "CASE WHEN")?;
        } else if let Some(operand) = operand {
            canonicalize_boolean_pair(operand, condition, types)?;
        }
        validate_expression(condition, types, catalog, context)?;
        validate_expression(result, types, catalog, context)?;
    }
    if let Some(result) = else_expr {
        validate_expression(result, types, catalog, context)?;
    }
    Ok(())
}

fn coerce_numeric_pair(left: &mut Expr, right: &mut Expr, types: &ResultTypes, catalog: &Catalog) {
    use crate::sql::numeric_comparison::NumericComparisonDomain;

    let (Some(left_type), Some(right_type)) =
        (types.expression_type(left), types.expression_type(right))
    else {
        return;
    };
    // Carrier metadata alone cannot establish a PostgreSQL float8 signature.
    if (left_type == DataType::Float && !types.proven_float8(left, catalog))
        || (right_type == DataType::Float && !types.proven_float8(right, catalog))
    {
        return;
    }

    if NumericComparisonDomain::resolve(&left_type, &right_type) == NumericComparisonDomain::Float8
    {
        *left = cassie_binder::conditional::float_carrier(std::mem::replace(left, Expr::Null));
        *right = cassie_binder::conditional::float_carrier(std::mem::replace(right, Expr::Null));
    }
}

fn canonicalize_boolean_pair(
    left: &mut Expr,
    right: &mut Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if types.expression_type(left) == Some(DataType::Boolean) {
        require_boolean(right, types, "Boolean comparison")?;
    }
    if types.expression_type(right) == Some(DataType::Boolean) {
        require_boolean(left, types, "Boolean comparison")?;
    }
    Ok(())
}

/// Validates a query inside an expression or a `WITH` list and returns the types
/// that its expressions see.
pub(super) fn validate_nested_statement(
    statement: &mut super::ParsedStatement,
    outer: &ResultTypes,
    correlated: bool,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Option<ResultTypes>, CassieError> {
    if let super::QueryStatement::Select(select) = &mut statement.statement {
        let names = outer.cte_schemas().keys().cloned().collect();
        let mut scoped = select.clone();
        resolve_nested_sources(&mut scoped, &names, catalog, context)?;
        let mut types = ResultTypes::for_scope_with_parent(
            &scoped.source,
            &scoped.ctes,
            catalog,
            context,
            outer,
            outer.parameter_types(),
        )?
        .with_resolved_coalesce_domains(outer.resolved_coalesce_domains());
        if correlated {
            types = types.with_outer_fields(outer);
        }
        nested_catalog_sources::retain_resolved_virtual_views(select, &scoped);
        validate_select_with_types(select, &types, catalog, context)?;
        return Ok(Some(types));
    }
    Ok(None)
}
