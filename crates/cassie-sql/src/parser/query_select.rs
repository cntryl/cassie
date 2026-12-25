use super::{
    parse_named_windows, parse_parenthesized_prefix, parse_projection_item_with_named_windows,
    parse_query_source, CommonTableExpression, Expr, HashSet, NamedWindows, OrderExpr,
    ParsedStatement, QuerySource, QueryStatement, SqlError,
};
use crate::ast::WindowFunctionCall;
use crate::ast::{SelectSet, SelectStatement, SetOperator};
use crate::parser::clauses::{
    find_top_level_keyword, find_top_level_union, parse_clauses, Clause, ClauseMatch, ClauseToken,
};
use crate::parser::expr::{parse_expression, parse_order_by, split_csv};
use crate::parser::order_ordinals::{resolve_order_ordinals, resolve_set_order_ordinals};

#[path = "query_select/grouping_sets.rs"]
mod grouping_sets;
#[path = "pagination.rs"]
mod pagination;
#[path = "query_select/parentheses.rs"]
mod parentheses;
#[path = "values.rs"]
mod values;

pub(super) fn parse_select_statement(
    sql: &str,
    withs: Vec<CommonTableExpression>,
    recursive: bool,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = crate::parser::lexical::trim_separators(sql)
        .trim_end_matches(';')
        .trim();
    let (trimmed, parenthesized) = strip_query_parentheses(trimmed)?;
    // Parentheses hold a whole query, its `WITH` list included. A second list
    // after a first one is refused below.
    if parenthesized
        && withs.is_empty()
        && crate::parser::lexical::pattern_end(trimmed, 0, "with").is_some()
    {
        return parse_parenthesized_with(trimmed);
    }

    if let Some(parts) = parentheses::split(trimmed) {
        return parentheses::parse(trimmed, parts, withs, recursive);
    }
    parse_query_body(sql, trimmed, withs, recursive)
}

/// Parses the query `trimmed`, which is `sql` without the parentheses around it.
fn parse_query_body(
    sql: &str,
    trimmed: &str,
    withs: Vec<CommonTableExpression>,
    recursive: bool,
) -> Result<ParsedStatement, SqlError> {
    if let Some(end) = crate::parser::lexical::pattern_end(trimmed, 0, "table") {
        let select = format!(
            "SELECT * FROM {}",
            crate::parser::lexical::trim_separators(&trimmed[end..])
        );
        return parse_query_body(&select, &select, withs, recursive);
    }
    if let Some((set_pos, set_len, set_operator)) = find_set_operation(trimmed) {
        return parse_set_select_statement(
            trimmed,
            withs,
            recursive,
            set_pos,
            set_len,
            set_operator,
        );
    }

    ensure_select_statement(trimmed)?;
    if crate::parser::lexical::pattern_end(trimmed, 0, "values").is_some() {
        return values::parse(trimmed, withs, recursive);
    }

    let after_select_raw = &trimmed[6..];
    let after_select = crate::parser::lexical::trim_separators(after_select_raw);
    let after_select_offset = 6 + crate::parser::lexical::separator_end(after_select_raw, 0);
    let (mut select_part, select_offset, rest, source) =
        split_select_projection_and_rest(after_select)?;
    let (distinct, distinct_on, distinct_offset) = parse_distinct_clause(&mut select_part)?;
    // An empty target list is legal only without DISTINCT, and `INTO` needs a target.
    if select_part.is_empty() && (distinct || !distinct_on.is_empty()) {
        return Err(SqlError::syntax(
            "missing projection in SELECT statement".into(),
        ));
    }
    if select_part.eq_ignore_ascii_case("into") {
        return Err(SqlError::syntax("SELECT INTO requires a target".into()));
    }
    let clauses = parse_clauses(rest)?;
    let source =
        resolve_select_source(rest, &clauses, source).map_err(|error| error.within(sql, rest))?;
    let window_sql = clauses
        .iter()
        .enumerate()
        .find(|(_, clause)| matches!(clause.token, ClauseToken::Recognized(Clause::Window)))
        .map(|(index, clause)| {
            let next = clauses
                .get(index + 1)
                .map_or_else(|| rest.len(), |clause| clause.position);
            clause_value(rest, clause, next).map(|(_, value)| value.to_owned())
        })
        .transpose()?;
    let named_windows = window_sql
        .as_deref()
        .map(parse_named_windows)
        .transpose()?
        .unwrap_or_default();
    let parsed_clauses =
        super::with_named_windows(&named_windows, || parse_select_clauses(rest, &clauses))?;
    let mut projection = if select_part.is_empty() {
        Vec::new()
    } else {
        super::with_named_windows(&named_windows, || {
            parse_projection_items(&select_part, &named_windows)
        })
        .map_err(|error| {
            error
                .offset_position(after_select_offset + select_offset + distinct_offset)
                .within(sql, trimmed)
        })?
    };
    let mut source = if rest.is_empty() && matches!(source, QuerySource::SingleRow) {
        projection_partition_ancestors(&mut projection).unwrap_or(source)
    } else {
        source
    };
    let (filter, group_by, having, order) = super::with_named_windows(&named_windows, || {
        let filter = parsed_clauses
            .where_sql
            .as_deref()
            .map(parse_expression)
            .transpose()?;
        let group_by = parse_group_by_clause(parsed_clauses.group_sql.as_deref())?;
        let having = parsed_clauses
            .having_sql
            .as_deref()
            .map(parse_expression)
            .transpose()?;
        let order = parsed_clauses
            .order_sql
            .as_deref()
            .map(parse_order_by)
            .transpose()?
            .unwrap_or_default();
        Ok::<_, SqlError>((filter, group_by, having, order))
    })?;
    reject_window_expression(filter.as_ref(), "WHERE")?;
    reject_window_expression(having.as_ref(), "HAVING")?;
    reject_window_expression(parsed_clauses.limit.as_ref(), "LIMIT")?;
    reject_window_expression(parsed_clauses.offset.as_ref(), "OFFSET")?;
    for expression in &group_by {
        reject_window_expression(Some(expression), "GROUP BY")?;
    }
    for expression in &distinct_on {
        reject_window_expression(Some(expression), "DISTINCT ON")?;
    }
    reject_join_windows(&source)?;
    let wildcard_columns = graph_table_wildcard_columns(&source);
    let mut order = resolve_order_ordinals(order, &projection, &wildcard_columns)?;
    lift_window_expressions(&mut projection, &mut order)?;
    lift_select_set_functions(&mut projection, &mut order, &mut source)?;

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::Select(Box::new(SelectStatement {
            source,
            ctes: withs,
            recursive,
            distinct,
            distinct_on,
            projection,
            filter,
            group_by,
            grouping_subtotal: parsed_clauses.grouping_subtotal,
            having,
            order,
            limit: parsed_clauses.limit,
            offset: parsed_clauses.offset,
            set: None,
        })),
    })
}

fn lift_select_set_functions(
    projection: &mut [super::SelectItem],
    order: &mut [super::OrderExpr],
    source: &mut QuerySource,
) -> Result<(), SqlError> {
    if order.is_empty() && is_object_keys_alone(projection) {
        return Ok(());
    }
    let mut calls = Vec::new();
    let mut labels = Vec::new();
    for item in projection {
        let root_output = match item {
            super::SelectItem::Function { function, alias }
                if crate::registry::table_sources::is_generated(&function.name) =>
            {
                Some(alias.clone().unwrap_or_else(|| {
                    function
                        .name
                        .rsplit('.')
                        .next()
                        .unwrap_or(&function.name)
                        .to_owned()
                }))
            }
            _ => None,
        };
        let expression = match item {
            super::SelectItem::Function { function, .. } => {
                Expr::Function(Box::new(function.clone()))
            }
            super::SelectItem::Expr { expr, .. } => expr.clone(),
            _ => continue,
        };
        let mut expression = expression;
        lift_set_functions_in_expr(&mut expression, &mut calls, &mut labels)?;
        match item {
            super::SelectItem::Function { function, alias } => {
                if let Expr::Function(changed) = expression {
                    *function = *changed;
                } else {
                    *item = super::SelectItem::Expr {
                        expr: expression,
                        alias: alias.take().or(root_output),
                    };
                }
            }
            super::SelectItem::Expr { expr, .. } => *expr = expression,
            _ => unreachable!("selected expression item"),
        }
    }
    // An ORDER BY key that is a selected call sorts by its column.
    for key in order {
        lift_selected_calls(&mut key.expr, &calls, &labels);
    }
    if calls.is_empty() {
        return Ok(());
    }
    let generated = QuerySource::Aliased {
        source: Box::new(QuerySource::TableFunction {
            name: crate::ast::SELECT_SET_FUNCTIONS.to_owned(),
            function: crate::ast::FunctionCall {
                name: crate::ast::SELECT_SET_FUNCTIONS.to_owned(),
                args: calls,
                ..crate::ast::FunctionCall::default()
            },
            lateral: true,
            with_ordinality: false,
            form: None,
        }),
        alias: "__select_srf".to_owned(),
        column_aliases: labels,
    };
    *source = if matches!(source, QuerySource::SingleRow) {
        generated
    } else {
        QuerySource::Join {
            left: Box::new(std::mem::replace(source, QuerySource::SingleRow)),
            right: Box::new(generated),
            kind: super::JoinKind::Cross,
            on: Expr::BoolLiteral(true),
            using: Vec::new(),
        }
    };
    Ok(())
}

/// Whether the select list is one call for the keys of an object. The projection
/// expands its rows itself, within the memory of the query.
fn is_object_keys_alone(projection: &[super::SelectItem]) -> bool {
    let [super::SelectItem::Function { function, .. }] = projection else {
        return false;
    };
    crate::registry::table_sources::is_bare_object_keys(&function.name)
        && !function
            .args
            .iter()
            .any(|argument| argument.any_descendant_or_self(&mut is_select_set_function))
}

fn is_select_set_function(expression: &Expr) -> bool {
    matches!(expression, Expr::Function(function)
        if crate::registry::table_sources::is_generated(&function.name)
            && !function
                .name
                .eq_ignore_ascii_case(crate::ast::SELECT_SET_FUNCTIONS))
}

fn lift_selected_calls(expression: &mut Expr, calls: &[Expr], labels: &[String]) {
    if is_select_set_function(expression) {
        // Positions are no part of the tree, so equal calls print alike.
        let wanted = format!("{expression:?}");
        let selected = |call: &Expr| format!("{call:?}") == wanted;
        if let Some(index) = calls.iter().position(selected) {
            *expression = Expr::Column(format!("__select_srf.{}", labels[index]));
        }
        return;
    }
    let _ = expression.try_visit_children_mut::<()>(|child| {
        lift_selected_calls(child, calls, labels);
        Ok(())
    });
}

/// `PostgreSQL` evaluates no set function in `CASE`, `COALESCE` or the argument
/// of an aggregate.
fn reject_set_function_context(expression: &Expr) -> Result<(), SqlError> {
    let context = match expression {
        Expr::Case { .. } => "set-returning functions are not allowed in CASE",
        Expr::Function(function) if function.name.eq_ignore_ascii_case("coalesce") => {
            "set-returning functions are not allowed in COALESCE"
        }
        Expr::Function(function)
            if crate::registry::functions::is_aggregate_function(&function.name) =>
        {
            "aggregate function calls cannot contain set-returning function calls"
        }
        _ => return Ok(()),
    };
    if expression.any_descendant_or_self(&mut is_select_set_function) {
        return Err(SqlError::diagnostic("0A000", context.to_owned()));
    }
    Ok(())
}

fn lift_set_functions_in_expr(
    expression: &mut Expr,
    calls: &mut Vec<Expr>,
    labels: &mut Vec<String>,
) -> Result<(), SqlError> {
    reject_set_function_context(expression)?;
    if let Expr::Function(function) = expression {
        if crate::registry::table_sources::is_generated(&function.name)
            && !function
                .name
                .eq_ignore_ascii_case(crate::ast::SELECT_SET_FUNCTIONS)
        {
            if set_function_output_columns(function) > 1 {
                return Err(SqlError::diagnostic(
                    "0A000",
                    format!(
                        "multi-column set-returning function {} cannot stand in a SELECT expression",
                        function.name
                    ),
                ));
            }
            if function.expressions().any(contains_window_expression) {
                return Err(SqlError::diagnostic(
                    "0A000",
                    "a window function cannot provide a SELECT-list set function argument".into(),
                ));
            }
            let column = format!("srf_{}", calls.len() + 1);
            calls.push(Expr::Function(Box::new((**function).clone())));
            labels.push(column.clone());
            *expression = Expr::Column(format!("__select_srf.{column}"));
            return Ok(());
        }
    }
    let mut failure = None;
    let _ = expression.try_visit_children_mut::<()>(|child| {
        if failure.is_none() {
            failure = lift_set_functions_in_expr(child, calls, labels).err();
        }
        Ok(())
    });
    failure.map_or(Ok(()), Err)
}

fn set_function_output_columns(function: &crate::ast::FunctionCall) -> usize {
    if crate::registry::table_sources::json_element_source(&function.name)
        .is_some_and(|source| source.each)
    {
        return 2;
    }
    if crate::registry::table_sources::record_source(&function.name).is_some() {
        return 2;
    }
    if crate::registry::table_sources::is_unnest(&function.name) {
        return function.args.len().max(1);
    }
    1
}

fn reject_window_expression(expression: Option<&Expr>, clause: &str) -> Result<(), SqlError> {
    if expression.is_some_and(contains_window_expression) {
        return Err(SqlError::diagnostic(
            "42P20",
            format!("window functions are not allowed in {clause}"),
        ));
    }
    Ok(())
}

fn reject_join_windows(source: &QuerySource) -> Result<(), SqlError> {
    match source {
        QuerySource::Join {
            left, right, on, ..
        } => {
            reject_join_windows(left)?;
            reject_join_windows(right)?;
            reject_window_expression(Some(on), "JOIN ON")
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            reject_join_windows(source)
        }
        _ => Ok(()),
    }
}

fn contains_window_expression(expression: &Expr) -> bool {
    if matches!(
        expression,
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::ast::WINDOW_EXPRESSION_FUNCTION)
    ) {
        return true;
    }
    expression.any_descendant_or_self(&mut |node| {
        matches!(
            node,
            Expr::Function(function)
                if function
                    .name
                    .eq_ignore_ascii_case(crate::ast::WINDOW_EXPRESSION_FUNCTION)
        )
    })
}

fn lift_window_expressions(
    projection: &mut Vec<super::SelectItem>,
    order: &mut [OrderExpr],
) -> Result<(), SqlError> {
    let mut next = projection
        .iter()
        .filter(|item| matches!(item, super::SelectItem::WindowFunction { .. }))
        .count();
    let mut windows = Vec::new();
    for item in projection.iter_mut() {
        let expression = match item {
            super::SelectItem::Function { function, .. } => {
                Some(Expr::Function(Box::new(function.clone())))
            }
            super::SelectItem::Expr { expr, .. } => Some(expr.clone()),
            _ => None,
        };
        if let Some(mut expression) = expression {
            lift_in_expression(&mut expression, &mut next, &mut windows)?;
            match item {
                super::SelectItem::Function { function, alias } => {
                    let Expr::Function(changed) = expression else {
                        *item = super::SelectItem::Expr {
                            expr: expression,
                            alias: alias.take(),
                        };
                        continue;
                    };
                    *function = *changed;
                }
                super::SelectItem::Expr { expr, .. } => *expr = expression,
                _ => unreachable!("selected expression item"),
            }
        }
    }
    for order in order {
        lift_in_expression(&mut order.expr, &mut next, &mut windows)?;
    }
    projection.extend(windows);
    Ok(())
}

fn lift_in_expression(
    expression: &mut Expr,
    next: &mut usize,
    windows: &mut Vec<super::SelectItem>,
) -> Result<(), SqlError> {
    if let Expr::Function(function) = expression {
        if function
            .name
            .eq_ignore_ascii_case(crate::ast::WINDOW_EXPRESSION_FUNCTION)
        {
            let [Expr::StringLiteral(encoded), Expr::IntegerLiteral(slot)] =
                function.args.as_mut_slice()
            else {
                return Err(SqlError::syntax("invalid window expression marker".into()));
            };
            let call: WindowFunctionCall = serde_json::from_str(encoded)
                .map_err(|_| SqlError::syntax("invalid window expression marker".into()))?;
            let index = *next;
            *next += 1;
            *slot = i64::try_from(index).unwrap_or(i64::MAX);
            windows.push(super::SelectItem::WindowFunction {
                function: call,
                alias: Some(format!("\0cassie_window_value_{index}")),
            });
            return Ok(());
        }
    }
    expression
        .try_visit_children_mut::<()>(|child| {
            lift_in_expression(child, next, windows).map_err(|_| ())
        })
        .map_err(|_| SqlError::syntax("invalid window expression marker".into()))
}

fn graph_table_wildcard_columns(source: &QuerySource) -> Vec<String> {
    let source = match source {
        QuerySource::Aliased { source, .. } => source.as_ref(),
        source => source,
    };
    let QuerySource::TableFunction {
        form: Some(form), ..
    } = source
    else {
        return Vec::new();
    };
    let crate::ast::TableFunctionForm::GraphTable(table) = form.as_ref() else {
        return Vec::new();
    };
    table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            column
                .output_name()
                .unwrap_or_else(|| crate::table_sources::physical_name(index))
        })
        .collect()
}

/// For a lone set-returning catalog call without FROM, each function row becomes
/// an output row. Reuse the same relation shape and execution as the FROM form.
fn projection_partition_ancestors(projection: &mut [super::SelectItem]) -> Option<QuerySource> {
    let [item] = projection else {
        return None;
    };
    let super::SelectItem::Function { function, alias } = item else {
        return None;
    };
    if !crate::registry::table_sources::is_partition_ancestors(&function.name) {
        return None;
    }
    let label = "pg_partition_ancestors";
    let source = QuerySource::Aliased {
        source: Box::new(QuerySource::TableFunction {
            name: function.name.clone(),
            function: function.clone(),
            lateral: true,
            with_ordinality: false,
            form: None,
        }),
        alias: label.to_owned(),
        column_aliases: vec![label.to_owned()],
    };
    *item = super::SelectItem::Column {
        name: label.to_owned(),
        alias: alias.take(),
    };
    Some(source)
}

pub(super) fn parse_set_select_statement(
    trimmed: &str,
    withs: Vec<CommonTableExpression>,
    recursive: bool,
    set_pos: usize,
    token_len: usize,
    operator: SetOperator,
) -> Result<ParsedStatement, SqlError> {
    let mut operand_sql = vec![trimmed[..set_pos].trim()];
    let mut operators = vec![operator];
    let mut rest = trimmed[set_pos + token_len..].trim();
    while let Some((position, len, operator)) = find_set_operation(rest) {
        operand_sql.push(rest[..position].trim());
        operators.push(operator);
        rest = rest[position + len..].trim();
    }
    if operand_sql.iter().any(|sql| sql.is_empty()) || rest.is_empty() {
        return Err(SqlError::new(
            "set operation requires both SELECT operands".into(),
        ));
    }

    let (last_sql, global_order, global_limit, global_offset) =
        split_set_right_and_global_clauses(rest)?;
    let mut operands = Vec::with_capacity(operand_sql.len() + 1);
    let mut first_projection = None;
    for sql in operand_sql
        .into_iter()
        .chain(std::iter::once(last_sql.as_str()))
    {
        let (operand, projection) = parse_set_operand(sql)?;
        first_projection.get_or_insert(projection);
        operands.push(operand);
    }
    let first_projection = first_projection.expect("first set operand");

    let mut root = build_set_tree(operands, &operators);
    root.ctes = withs;
    root.recursive = recursive;
    root.order = resolve_set_order_ordinals(global_order, &first_projection)?;
    root.limit = global_limit;
    root.offset = global_offset;
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::Select(Box::new(root)),
    })
}

/// A `WITH` query inside parentheses, which has to read: one that writes can
/// stand only at the top of a statement.
fn parse_parenthesized_with(sql: &str) -> Result<ParsedStatement, SqlError> {
    let parsed = super::parse_with_statement(sql)?;
    if matches!(parsed.statement, QueryStatement::Select(_)) {
        Ok(parsed)
    } else {
        Err(SqlError::syntax(
            "a WITH query that writes cannot stand in parentheses".into(),
        ))
    }
}

fn parse_set_operand(sql: &str) -> Result<(SelectStatement, Vec<super::SelectItem>), SqlError> {
    let (sql, parenthesized) = strip_query_parentheses(sql)?;
    if !parenthesized && parentheses::split(sql).is_some() {
        return Err(SqlError::syntax(
            "a set operand with its own ORDER BY or LIMIT needs parentheses around it".into(),
        ));
    }
    let parsed = if parenthesized && crate::parser::lexical::pattern_end(sql, 0, "with").is_some() {
        super::parse_with_statement(sql)?
    } else {
        parse_select_statement(sql, Vec::new(), false)?
    };
    match parsed.statement {
        QueryStatement::Select(select) => {
            let projection = select.projection.clone();
            let operand = if parenthesized {
                derived_set_operand(*select)
            } else {
                *select
            };
            Ok((operand, projection))
        }
        _ => Err(SqlError::new(
            "set operation requires SELECT operands".into(),
        )),
    }
}

fn strip_query_parentheses(mut sql: &str) -> Result<(&str, bool), SqlError> {
    let mut stripped = false;
    for _ in 0..=128 {
        let Some(inner) = crate::parser::clauses::strip_parentheses(sql) else {
            return Ok((sql, stripped));
        };
        stripped = true;
        sql = inner;
    }
    Err(SqlError::resource_limit(
        "set operand nesting exceeds 128 levels".into(),
    ))
}

/// Folds operands into a tree where every operator is left-associative and
/// `INTERSECT` binds tighter than `UNION` and `EXCEPT`, as in PostgreSQL.
fn build_set_tree(operands: Vec<SelectStatement>, operators: &[SetOperator]) -> SelectStatement {
    let mut operands = operands.into_iter();
    let mut terms = Vec::new();
    let mut term_operators = Vec::new();
    let mut term = operands.next().expect("set operation has a first operand");
    for (&operator, operand) in operators.iter().zip(operands) {
        if matches!(operator, SetOperator::Intersect | SetOperator::IntersectAll) {
            term = combine_set_operands(term, operator, operand);
        } else {
            terms.push(term);
            term_operators.push(operator);
            term = operand;
        }
    }
    terms.push(term);

    let mut terms = terms.into_iter();
    let mut root = terms.next().expect("set operation has a first term");
    for (operator, term) in term_operators.into_iter().zip(terms) {
        root = combine_set_operands(root, operator, term);
    }
    root
}

/// Keep the left operand intact when it contains a completed set operation.
/// Repeated UNIONs are associative over rows, but their pairwise type
/// resolution is observable (two unknown inputs resolve to text).
fn combine_set_operands(
    left: SelectStatement,
    operator: SetOperator,
    right: SelectStatement,
) -> SelectStatement {
    let mut root = if left.set.is_some() {
        derived_set_operand(left)
    } else {
        left
    };
    root.set = Some(Box::new(SelectSet {
        operator,
        right: Box::new(right),
    }));
    root
}

fn derived_set_operand(select: SelectStatement) -> SelectStatement {
    SelectStatement {
        source: QuerySource::Subquery {
            alias: "__set_operand".to_string(),
            select: Box::new(select),
            lateral: false,
        },
        ctes: Vec::new(),
        recursive: false,
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![super::SelectItem::Wildcard],
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }
}

/// Returns the byte offset, byte length and operator of the first top-level
/// set operation in `sql`.
#[must_use]
pub(super) fn find_set_operation(sql: &str) -> Option<(usize, usize, SetOperator)> {
    let union = find_top_level_union(sql).map(|(position, len, all)| {
        let operator = if all {
            SetOperator::UnionAll
        } else {
            SetOperator::Union
        };
        (position, len, operator)
    });
    [
        ("intersect", SetOperator::Intersect),
        ("except", SetOperator::Except),
    ]
    .into_iter()
    .filter_map(|(token, operator)| {
        find_top_level_keyword(sql, 0, token).map(|pos| {
            let end = pos + token.len();
            let next = crate::parser::lexical::separator_end(sql, end);
            if let Some(all_end) = crate::parser::lexical::pattern_end(sql, next, "all") {
                let all = if operator == SetOperator::Intersect {
                    SetOperator::IntersectAll
                } else {
                    SetOperator::ExceptAll
                };
                return (pos, all_end - pos, all);
            }
            let end = crate::parser::lexical::pattern_end(sql, next, "distinct").unwrap_or(end);
            (pos, end - pos, operator)
        })
    })
    .chain(union)
    .min_by_key(|(position, _, _)| *position)
}

type ResultClauses = (Vec<OrderExpr>, Option<Expr>, Option<Expr>);
type SetRightAndResultClauses = (String, Vec<OrderExpr>, Option<Expr>, Option<Expr>);

pub(super) fn split_set_right_and_global_clauses(
    right_sql: &str,
) -> Result<SetRightAndResultClauses, SqlError> {
    let trimmed = crate::parser::lexical::trim_separators(right_sql);
    if trimmed.starts_with('(') {
        let close = crate::parser::lexical::matching_paren(trimmed, 0)
            .ok_or_else(|| SqlError::syntax("unclosed set operand".into()))?;
        let rest = crate::parser::lexical::trim_separators(&trimmed[close + 1..]);
        let (order, limit, offset) = if rest.is_empty() {
            (Vec::new(), None, None)
        } else {
            parse_global_result_clauses(rest)?
        };
        return Ok((trimmed[..=close].to_string(), order, limit, offset));
    }
    ensure_select_statement(trimmed)?;

    let prefix = if crate::parser::lexical::pattern_end(trimmed, 0, "values").is_some() {
        "VALUES"
    } else {
        "SELECT"
    };
    let after_select = crate::parser::lexical::trim_separators(&trimmed[prefix.len()..]);
    let clauses = parse_clauses(after_select)?;
    let Some(global_start) = clauses
        .iter()
        .find(|clause| {
            matches!(
                clause.token,
                ClauseToken::Recognized(
                    Clause::Order | Clause::Limit | Clause::Offset | Clause::Fetch
                )
            )
        })
        .map(|clause| clause.position)
    else {
        return Ok((trimmed.to_string(), Vec::new(), None, None));
    };

    let right_without_global = format!("{prefix} {}", after_select[..global_start].trim());
    let global_rest = after_select[global_start..].trim();
    let (order, limit, offset) = parse_global_result_clauses(global_rest)?;
    Ok((right_without_global, order, limit, offset))
}

pub(super) fn parse_global_result_clauses(rest: &str) -> Result<ResultClauses, SqlError> {
    let clauses = parse_clauses(rest)?;
    // Text before the first clause belongs to nothing.
    if clauses.first().is_none_or(|clause| clause.position > 0) {
        return Err(SqlError::syntax(format!(
            "syntax error at or near '{rest}'"
        )));
    }
    pagination::validate_fetch_order(&clauses)?;
    let mut order = Vec::new();
    let mut limit = None;
    let mut offset = None;
    let mut seen = HashSet::new();

    for (idx, clause) in clauses.iter().enumerate() {
        let next_pos = clauses
            .get(idx + 1)
            .map_or_else(|| rest.len(), |clause| clause.position);
        let ClauseToken::Recognized(kind) = clause.token else {
            return Err(SqlError::new(format!(
                "unsupported clause '{}'",
                clause.text()
            )));
        };
        if !matches!(
            kind,
            Clause::Order | Clause::Limit | Clause::Offset | Clause::Fetch
        ) {
            return Err(SqlError::new(format!(
                "unsupported global set operation clause '{}'",
                clause.text()
            )));
        }
        let start = clause.end;
        let raw_value = rest[start..next_pos].trim();
        if raw_value.is_empty() {
            return Err(SqlError::new(format!(
                "missing value for clause '{}'",
                clause.text()
            )));
        }

        match kind {
            Clause::Order => {
                if !seen.insert("order by") {
                    return Err(SqlError::new("duplicate ORDER BY clause".into()));
                }
                order = parse_order_by(raw_value)?;
            }
            Clause::Limit | Clause::Fetch => {
                if !seen.insert("limit") {
                    return Err(SqlError::new("duplicate LIMIT clause".into()));
                }
                limit = if matches!(kind, Clause::Fetch) {
                    pagination::parse_fetch(raw_value)?
                } else {
                    pagination::parse_bound(raw_value, false)?
                };
            }
            Clause::Offset => {
                if !seen.insert("offset") {
                    return Err(SqlError::new("duplicate OFFSET clause".into()));
                }
                offset = pagination::parse_offset(raw_value)?;
            }
            Clause::Where | Clause::Group | Clause::Having | Clause::Window => {
                unreachable!()
            }
        }
    }

    Ok((order, limit, offset))
}

fn ensure_select_statement(sql: &str) -> Result<(), SqlError> {
    if crate::parser::lexical::pattern_end(sql, 0, "select").is_some()
        || crate::parser::lexical::pattern_end(sql, 0, "values").is_some()
    {
        Ok(())
    } else {
        Err(SqlError::new(
            "only SELECT statements are supported in this stage".into(),
        ))
    }
}

fn split_select_projection_and_rest(
    after_select: &str,
) -> Result<(String, usize, &str, Option<QuerySource>), SqlError> {
    let from_pos = find_top_level_keyword(after_select, 0, "from");
    if let Some(from_pos) = from_pos {
        // An empty list is PostgreSQL's zero-column `SELECT FROM t`.
        let select_part = after_select[..from_pos].trim();

        let rest = after_select[from_pos + 4..].trim();
        if rest.is_empty() {
            return Err(SqlError::new("missing collection in FROM".into()));
        }

        let projection_source = &after_select[..from_pos];
        let offset = projection_source.len() - projection_source.trim_start().len();
        return Ok((select_part.to_string(), offset, rest, None));
    }

    let clauses = parse_clauses(after_select)?;
    let first_clause = clauses
        .first()
        .map_or_else(|| after_select.len(), |clause| clause.position);
    let select_part = after_select[..first_clause].trim();

    let rest = after_select[first_clause..].trim();
    if !rest.is_empty() && clauses.is_empty() {
        return Err(SqlError::new(
            "unexpected tokens after SELECT projection".into(),
        ));
    }

    let projection_source = &after_select[..first_clause];
    Ok((
        select_part.to_string(),
        projection_source.len() - projection_source.trim_start().len(),
        rest,
        Some(QuerySource::SingleRow),
    ))
}

fn parse_distinct_clause(select_part: &mut String) -> Result<(bool, Vec<Expr>, usize), SqlError> {
    if let Some(end) = crate::parser::lexical::pattern_end(select_part, 0, "all") {
        let remainder = &select_part[end..];
        let leading = crate::parser::lexical::separator_end(remainder, 0);
        *select_part = remainder[leading..].to_string();
        return Ok((false, Vec::new(), end + leading));
    }
    let mut distinct_on = Vec::new();
    let select_part_lower = select_part.to_ascii_lowercase();
    if let Some(end) = crate::parser::lexical::pattern_end(select_part, 0, "distinct on") {
        let raw_after_distinct_on = &select_part[end..];
        let leading_after_distinct_on =
            crate::parser::lexical::separator_end(raw_after_distinct_on, 0);
        let after_distinct_on = crate::parser::lexical::trim_separators(raw_after_distinct_on);
        let (raw_distinct_on, remainder) = parse_parenthesized_prefix(after_distinct_on)
            .ok_or_else(|| {
                SqlError::new("DISTINCT ON requires a parenthesized expression list".into())
            })?;
        if raw_distinct_on.trim().is_empty() {
            return Err(SqlError::new(
                "DISTINCT ON requires at least one expression".into(),
            ));
        }
        distinct_on = split_csv(&raw_distinct_on)
            .into_iter()
            .map(parse_expression)
            .collect::<Result<Vec<_>, _>>()?;
        let leading = crate::parser::lexical::separator_end(remainder, 0);
        let projection_offset =
            end + leading_after_distinct_on + after_distinct_on.len() - remainder.len() + leading;
        *select_part = remainder[leading..].to_string();
        if select_part.is_empty() {
            return Err(SqlError::new(
                "missing projection in SELECT statement".into(),
            ));
        }
        if select_part.to_ascii_lowercase().starts_with("distinct") {
            return Err(SqlError::new("duplicate DISTINCT clause".into()));
        }
        return Ok((false, distinct_on, projection_offset));
    }

    if crate::parser::lexical::pattern_end(&select_part_lower, 0, "distinct").is_some() {
        let remainder = &select_part["distinct".len()..];
        let leading = crate::parser::lexical::separator_end(remainder, 0);
        *select_part = remainder[leading..].to_string();
        return Ok((true, distinct_on, "distinct".len() + leading));
    }

    Ok((false, distinct_on, 0))
}

fn resolve_select_source(
    rest: &str,
    clauses: &[ClauseMatch],
    source: Option<QuerySource>,
) -> Result<QuerySource, SqlError> {
    if let Some(source) = source {
        return Ok(source);
    }

    let first_clause = clauses
        .first()
        .map_or_else(|| rest.len(), |clause| clause.position);
    let from_source = rest[..first_clause].trim();
    if from_source.is_empty() {
        return Err(SqlError::new("missing collection in FROM".into()));
    }
    parse_query_source(from_source).map_err(|error| error.within(rest, from_source))
}

fn parse_projection_items(
    select_part: &str,
    named_windows: &NamedWindows,
) -> Result<Vec<super::SelectItem>, SqlError> {
    let projection_tokens = super::super::expr::split_csv_spans(select_part);
    let mut projection = Vec::with_capacity(projection_tokens.len());
    for (offset, token) in projection_tokens {
        projection.push(
            parse_projection_item_with_named_windows(
                crate::parser::lexical::trim_separators(token),
                named_windows,
            )
            .map_err(|error| error.offset_position(offset))?,
        );
    }
    Ok(projection)
}

fn parse_group_by_clause(raw: Option<&str>) -> Result<Vec<Expr>, SqlError> {
    raw.map(|raw| {
        split_csv(raw)
            .into_iter()
            .map(parse_group_by_expression)
            .collect::<Result<Vec<_>, _>>()
    })
    .transpose()
    .map(Option::unwrap_or_default)
}

fn parse_group_by_expression(raw: &str) -> Result<Expr, SqlError> {
    let expression = parse_expression(raw)?;
    if !matches!(expression, Expr::IntegerLiteral(_)) {
        return Ok(expression);
    }

    let mut unwrapped = crate::parser::lexical::trim_separators(raw);
    while let Some(inner) = crate::parser::clauses::strip_parentheses(unwrapped) {
        unwrapped = inner;
    }
    let Some(operand) = unwrapped.strip_prefix('+') else {
        return Ok(expression);
    };
    let operand = parse_expression(operand)?;
    if matches!(operand, Expr::IntegerLiteral(_)) {
        Ok(Expr::UnaryNumeric {
            expr: Box::new(operand),
            op: crate::ast::UnaryNumericOp::Plus,
        })
    } else {
        Ok(expression)
    }
}

struct ParsedSelectClauses {
    where_sql: Option<String>,
    group_sql: Option<String>,
    grouping_subtotal: bool,
    having_sql: Option<String>,
    window_sql: Option<String>,
    order_sql: Option<String>,
    limit: Option<Expr>,
    offset: Option<Expr>,
}

fn parse_select_clauses(
    rest: &str,
    clauses: &[ClauseMatch],
) -> Result<ParsedSelectClauses, SqlError> {
    pagination::validate_fetch_order(clauses)?;
    validate_window_clause_order(clauses)?;
    let mut parsed = ParsedSelectClauses {
        where_sql: None,
        group_sql: None,
        grouping_subtotal: false,
        having_sql: None,
        window_sql: None,
        order_sql: None,
        limit: None,
        offset: None,
    };
    let mut seen = HashSet::new();

    for (idx, clause) in clauses.iter().enumerate() {
        let next_pos = clauses
            .get(idx + 1)
            .map_or_else(|| rest.len(), |clause| clause.position);
        let (_, raw_value) = clause_value(rest, clause, next_pos)?;

        match clause.token {
            ClauseToken::Unsupported(kind) => {
                return Err(SqlError::new(format!("unsupported clause '{kind}'")));
            }
            ClauseToken::Recognized(kind) => match kind {
                Clause::Where => assign_clause(
                    &mut seen,
                    "where",
                    &mut parsed.where_sql,
                    raw_value.to_string(),
                    "duplicate WHERE clause",
                )?,
                Clause::Group => {
                    if !seen.insert("group by") {
                        return Err(SqlError::new("duplicate GROUP BY clause".into()));
                    }
                    if let Some((expression, subtotal)) = grouping_sets::grouping_key(raw_value)? {
                        parsed.grouping_subtotal = subtotal;
                        parsed.group_sql = Some(expression.to_string());
                    } else if grouping_sets::contains_unsupported_syntax(raw_value) {
                        return Err(SqlError::new("unsupported GROUP BY syntax".into()));
                    } else {
                        parsed.group_sql = Some(raw_value.to_string());
                    }
                }
                Clause::Having => assign_clause(
                    &mut seen,
                    "having",
                    &mut parsed.having_sql,
                    raw_value.to_string(),
                    "duplicate HAVING clause",
                )?,
                Clause::Window => assign_clause(
                    &mut seen,
                    "window",
                    &mut parsed.window_sql,
                    raw_value.to_string(),
                    "duplicate WINDOW clause",
                )?,
                Clause::Order => assign_clause(
                    &mut seen,
                    "order by",
                    &mut parsed.order_sql,
                    raw_value.to_string(),
                    "duplicate ORDER BY clause",
                )?,
                Clause::Limit | Clause::Fetch => {
                    if !seen.insert("limit") {
                        return Err(SqlError::new("duplicate LIMIT clause".into()));
                    }
                    parsed.limit = if matches!(kind, Clause::Fetch) {
                        pagination::parse_fetch(raw_value)?
                    } else {
                        pagination::parse_bound(raw_value, false)?
                    };
                }
                Clause::Offset => {
                    if !seen.insert("offset") {
                        return Err(SqlError::new("duplicate OFFSET clause".into()));
                    }
                    parsed.offset = pagination::parse_offset(raw_value)?;
                }
            },
        }
    }

    Ok(parsed)
}

fn validate_window_clause_order(clauses: &[ClauseMatch]) -> Result<(), SqlError> {
    let Some(window_index) = clauses
        .iter()
        .position(|clause| matches!(clause.token, ClauseToken::Recognized(Clause::Window)))
    else {
        return Ok(());
    };
    let follows_result_clause = clauses[..window_index].iter().any(|clause| {
        matches!(
            clause.token,
            ClauseToken::Recognized(Clause::Order | Clause::Limit | Clause::Offset | Clause::Fetch)
        )
    });
    let precedes_filter_clause = clauses[window_index + 1..].iter().any(|clause| {
        matches!(
            clause.token,
            ClauseToken::Recognized(Clause::Where | Clause::Group | Clause::Having)
        )
    });
    if follows_result_clause || precedes_filter_clause {
        return Err(SqlError::syntax("WINDOW clause is out of order".into()));
    }
    Ok(())
}

fn clause_value<'a>(
    rest: &'a str,
    clause: &ClauseMatch,
    next_pos: usize,
) -> Result<(&'a str, &'a str), SqlError> {
    let token_text = match clause.token {
        ClauseToken::Recognized(clause_kind) => clause_kind.token(),
        ClauseToken::Unsupported(kind) => kind,
    };
    let start = clause.end;
    if start > rest.len() || next_pos > rest.len() || start > next_pos {
        return Err(SqlError::new(format!(
            "unsupported or malformed clause placement: {}",
            clause.text()
        )));
    }

    let raw_value = rest[start..next_pos].trim();
    if raw_value.is_empty() {
        return Err(SqlError::new(format!(
            "missing value for clause '{}'",
            clause.text()
        )));
    }

    Ok((token_text, raw_value))
}

fn assign_clause(
    seen: &mut HashSet<&'static str>,
    key: &'static str,
    slot: &mut Option<String>,
    value: String,
    duplicate_error: &'static str,
) -> Result<(), SqlError> {
    if !seen.insert(key) {
        return Err(SqlError::new(duplicate_error.into()));
    }
    *slot = Some(value);
    Ok(())
}
