#[path = "query_window_frame.rs"]
mod window_frame;
#[path = "query_window_function.rs"]
mod window_function;
use super::clauses::{split_top_level, strip_parentheses};
use super::expr::{parse_alias, parse_expression, parse_function, split_csv, split_csv_spans};
use super::identifiers::parse_relation_path_prefix;
use super::{
    parse_decoded_child, CommonTableExpression, Expr, HashMap, HashSet, JoinKind, OrderExpr,
    ParsedStatement, QuerySource, QueryStatement, SelectItem, SqlError, SqlErrorKind,
    WindowFunctionCall,
};
use crate::ast::WindowFrame;
use std::cell::RefCell;

#[path = "query_select.rs"]
mod query_select;

#[path = "relation_alias.rs"]
mod relation_alias;

#[path = "graph_table_source.rs"]
mod graph_table_source;
#[path = "json_table_columns.rs"]
mod json_table_columns;
#[path = "json_table_source.rs"]
mod json_table_source;
#[path = "query_cte.rs"]
mod query_cte;
#[path = "query_table_sample.rs"]
mod query_table_sample;
#[path = "record_function_source.rs"]
mod record_function_source;
#[path = "set_function_source.rs"]
mod set_function_source;
use query_cte::parse_cte_list;

pub(super) fn parse_select_statement(
    sql: &str,
    withs: Vec<CommonTableExpression>,
    recursive: bool,
) -> Result<ParsedStatement, SqlError> {
    query_select::parse_select_statement(sql, withs, recursive)
}

pub(super) fn parse_with_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let remainder = super::lexical::trim_separators(&sql[4..]);
    let mut recursive = false;
    let after_recursive = if let Some(end) = super::lexical::pattern_end(remainder, 0, "recursive")
    {
        recursive = true;
        super::lexical::trim_separators(&remainder[end..])
    } else {
        remainder
    };
    let (ctes, main) = parse_cte_list(after_recursive, recursive)
        .map_err(|error| error.within(sql, after_recursive))?;
    let starts = |keyword| super::lexical::pattern_end(main, 0, keyword).is_some();
    let writes = ["insert", "update", "delete", "merge"]
        .into_iter()
        .any(starts);
    if recursive {
        if let Some(name) = crate::with_reads::unsupported_recursive_read(&ctes, writes) {
            return Err(SqlError::unsupported(format!(
                "WITH query \"{name}\" cannot be read here: WITH RECURSIVE naming a later or \
                 data-modifying query is not supported in a write"
            )));
        }
    }
    if ["insert", "update", "delete"].into_iter().any(starts) {
        return super::with_statement::parse(ctes, main);
    }
    if starts("merge") {
        return super::merge::parse_merge_statement(main, ctes);
    }
    if main.starts_with('(') || starts("select") || starts("values") {
        return parse_select_statement(main, ctes, recursive)
            .map_err(|error| error.within(sql, main));
    }
    Err(SqlError::new("missing SELECT after WITH clause".into()))
}

pub(super) fn parse_projection_items(raw: &str) -> Result<Vec<crate::ast::SelectItem>, SqlError> {
    parse_projection_items_with_named_windows(raw, &HashMap::new())
}

pub(super) fn parse_projection_items_with_named_windows(
    raw: &str,
    named_windows: &NamedWindows,
) -> Result<Vec<crate::ast::SelectItem>, SqlError> {
    let raw = super::lexical::trim_separators(raw);
    if raw.is_empty() {
        return Err(SqlError::new("missing projection".into()));
    }

    let mut projection = Vec::new();
    for (offset, token) in split_csv_spans(raw) {
        projection.push(
            parse_projection_item_with_named_windows(token, named_windows)
                .map_err(|error| error.offset_position(offset))?,
        );
    }

    Ok(projection)
}

pub(super) fn parse_projection_item_with_named_windows(
    raw: &str,
    named_windows: &NamedWindows,
) -> Result<SelectItem, SqlError> {
    let token = raw.trim();
    if token == "*" {
        return Ok(SelectItem::Wildcard);
    }
    // `(expr).*` is a field expansion of an expression, not a qualified wildcard.
    if token.ends_with(".*") && !token.starts_with('(') {
        let path = crate::column_identifier::ColumnIdentifierPath::parse_sql(token)
            .map_err(SqlError::new)?;
        if path.is_qualified() && path.final_name() == "*" {
            return Ok(SelectItem::Column {
                name: path.namespace_key(),
                alias: None,
            });
        }
    }

    let (expr_raw, mut alias) = parse_alias(token);
    if expr_raw.trim().is_empty() {
        return Err(SqlError::new("invalid projection item".into()));
    }
    if let Some(error) = unexpected_alias_token(token) {
        return Err(error);
    }
    let direct_window = parse_window_function_with_named_windows(expr_raw, named_windows);
    if let Some(function) = direct_window
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .cloned()
    {
        let alias = alias.or_else(|| {
            crate::registry::functions::aggregate_window_function(&function.name).and_then(|_| {
                function
                    .name
                    .get(..11)
                    .filter(|prefix| prefix.eq_ignore_ascii_case("pg_catalog."))
                    .map(|_| function.name[11..].to_ascii_lowercase())
            })
        });
        return Ok(SelectItem::WindowFunction { function, alias });
    }
    if alias.is_none()
        && super::clauses::find_top_level_keyword_span(expr_raw, 0, " over").is_some()
    {
        if let Some((left, label)) = split_bare_alias(expr_raw) {
            if let Some(function) = parse_window_function_with_named_windows(left, named_windows)? {
                alias = Some(label);
                return Ok(SelectItem::WindowFunction { function, alias });
            }
        }
    }
    let expr = match parse_expression(expr_raw) {
        Ok(expr) => expr,
        // `expr label` names the output column without `AS`. It is tried only when the item
        // is not an expression by itself, so no accepted spelling changes meaning.
        Err(error) => {
            if error.kind() == SqlErrorKind::ResourceLimit {
                return Err(error);
            }
            if let Some(error) = unexpected_projection_token(expr_raw) {
                return Err(error);
            }
            let split = if alias.is_none() {
                split_bare_alias(expr_raw)
            } else {
                None
            };
            let Some((left, label)) = split else {
                return Err(error);
            };
            let Ok(expr) = parse_expression(left) else {
                return Err(error);
            };
            alias = Some(label);
            expr
        }
    };
    let alias = alias.or_else(|| cast_output_name(&expr));
    Ok(match expr {
        Expr::Function(function) => SelectItem::Function {
            function: *function,
            alias,
        },
        Expr::RowCompare(_)
        | Expr::UnaryNumeric { .. }
        | Expr::IntegerNegate { .. }
        | Expr::Cast { .. }
        | Expr::Collate { .. }
        | Expr::Case { .. }
        | Expr::Binary { .. }
        | Expr::BoolLiteral(_)
        | Expr::Null
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::IsNull { .. }
        | Expr::TruthTest { .. }
        | Expr::InList { .. }
        | Expr::Between { .. }
        | Expr::Like { .. }
        | Expr::Not { .. }
        | Expr::ArraySubscript { .. }
        | Expr::Exists(_) => SelectItem::Expr { expr, alias },
        Expr::Subquery(ref subquery) => SelectItem::Expr {
            alias: alias.or_else(|| super::expr::subquery_output_name(subquery)),
            expr,
        },
        Expr::Column(name) => SelectItem::Column { name, alias },
    })
}

fn unexpected_projection_token(raw: &str) -> Option<SqlError> {
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = super::lexical::quoted_end(raw, index)
            .or_else(|| super::lexical::comment_end(raw, index))
        {
            index = end;
            continue;
        }
        let character = raw[index..].chars().next()?;
        if character.is_whitespace() {
            let remainder_start = super::lexical::separator_end(raw, index);
            let remainder = &raw[remainder_start..];
            let (alias, _, after_alias) = next_token_span(remainder)?;
            let (token, token_start, _) = next_token_span(&remainder[after_alias..])?;
            let token_offset = remainder_start + after_alias + token_start;
            if bare_sql_identifier(alias)
                && ![
                    "and", "between", "distinct", "from", "in", "is", "like", "not", "or",
                ]
                .iter()
                .any(|keyword| alias.eq_ignore_ascii_case(keyword))
                && parse_expression(raw[..index].trim()).is_ok()
                && bare_sql_identifier(token)
            {
                return Some(
                    SqlError::syntax(format!("syntax error at or near \"{token}\""))
                        .with_position(token_offset),
                );
            }
        }
        index += character.len_utf8();
    }
    None
}

fn next_token_span(raw: &str) -> Option<(&str, usize, usize)> {
    let leading = super::lexical::separator_end(raw, 0);
    let rest = raw.get(leading..)?;
    let end = if let Some(end) = super::lexical::quoted_end(rest, 0) {
        end
    } else {
        rest.find(char::is_whitespace).unwrap_or(rest.len())
    };
    (end > 0).then(|| (&rest[..end], leading, leading + end))
}

fn unexpected_alias_token(token: &str) -> Option<SqlError> {
    let (_, alias_start) = super::clauses::find_top_level_keyword_span(token, 0, " as ")?;
    let alias = &token[alias_start..];
    let (first, _, after_first) = next_token_span(alias)?;
    if !(bare_sql_identifier(first)
        || super::lexical::quoted_end(first, 0).is_some_and(|end| end == first.len()))
    {
        return None;
    }
    let (unexpected, unexpected_start, _) = next_token_span(&alias[after_first..])?;
    Some(
        SqlError::syntax(format!("syntax error at or near \"{unexpected}\""))
            .with_position(alias_start + after_first + unexpected_start),
    )
}

fn bare_sql_identifier(raw: &str) -> bool {
    let mut characters = raw.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
}

/// Splits `expr label` at its last top-level token when that token is an identifier.
fn split_bare_alias(raw: &str) -> Option<(&str, String)> {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    let mut index = 0;
    let mut start = None;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' => index = super::lexical::quoted_end(raw, index)?,
            b'(' => index = super::lexical::matching_paren(raw, index)? + 1,
            b'[' => index = super::lexical::matching_bracket(raw, index)? + 1,
            byte => {
                index += 1;
                if byte.is_ascii_whitespace() {
                    start = Some(index);
                }
            }
        }
    }
    let start = start?;
    let (left, label) = (raw[..start].trim_end(), &raw[start..]);
    let quoted =
        label.starts_with('"') && super::lexical::quoted_end(label, 0) == Some(label.len());
    let mut characters = label.chars();
    let bare = characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters
            .all(|character| character.is_alphanumeric() || matches!(character, '_' | '$'));
    if left.is_empty() || !(quoted || bare) {
        return None;
    }
    let label =
        super::identifiers::normalize_identifier(label).unwrap_or_else(|_| label.to_string());
    Some((left, label))
}

/// PostgreSQL names an unaliased cast of a column after that column, so
/// `SELECT e::text` returns a column `e` and `ORDER BY e` sorts the output.
fn cast_output_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Cast { expr: operand, .. } => match operand.as_ref() {
            Expr::Column(name) => crate::column_identifier::ColumnIdentifierPath::parse(name)
                .ok()
                .map(|path| path.declared_name()),
            nested => cast_output_name(nested),
        },
        _ => syntax_output_name(expr),
    }
}

/// The name of a column that holds syntax which is read as an internal function,
/// or a value taken from it. A field selection `(v).b` is named after its field,
/// `ARRAY[...]` and `ROW(...)` after their keyword.
fn syntax_output_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Function(function) => match (function.name.as_str(), function.args.as_slice()) {
            (crate::ast::FIELD_ACCESS_FUNCTION, [_, Expr::StringLiteral(field)]) => {
                Some(field.clone())
            }
            (crate::ast::ARRAY_CONSTRUCTOR_FUNCTION, _) => Some("array".to_owned()),
            (crate::ast::ROW_CONSTRUCTOR_FUNCTION, _) => Some("row".to_owned()),
            _ => None,
        },
        Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::ArraySubscript { array: expr, .. } => syntax_output_name(expr),
        _ => None,
    }
}

fn parse_window_function_with_named_windows(
    raw: &str,
    named_windows: &NamedWindows,
) -> Result<Option<WindowFunctionCall>, SqlError> {
    let Some((function_raw, over_raw)) = split_top_level(raw, " over") else {
        return Ok(None);
    };
    let function = super::aggregate_call::parse_function_for_window(function_raw.trim())?
        .ok_or_else(|| SqlError::new("window function requires function call".into()))?;
    let function = window_function::prepare(function)?;

    let (partition_by, order_by, frame) =
        if let Some(over_body) = strip_parentheses(over_raw.trim()) {
            parse_window_spec_with_named_windows(over_body, named_windows)?
        } else {
            let name = parse_window_name(over_raw.trim())?;
            named_windows
                .get(&name)
                .cloned()
                .ok_or_else(|| SqlError::new(format!("window \"{name}\" does not exist")))?
        };
    Ok(Some(WindowFunctionCall {
        name: function.name,
        args: function.args,
        filter: function.filter,
        partition_by,
        order_by,
        frame,
    }))
}

pub(super) fn parse_window_expression(raw: &str) -> Result<Option<Expr>, SqlError> {
    let named = ACTIVE_NAMED_WINDOWS.with(|active| active.borrow().clone());
    let empty = NamedWindows::new();
    let Some(function) =
        parse_window_function_with_named_windows(raw, named.as_ref().unwrap_or(&empty))?
    else {
        return Ok(None);
    };
    let encoded = serde_json::to_string(&function)
        .map_err(|error| SqlError::new(format!("cannot retain window expression: {error}")))?;
    Ok(Some(Expr::Function(Box::new(super::FunctionCall {
        name: crate::ast::WINDOW_EXPRESSION_FUNCTION.to_owned(),
        args: vec![Expr::StringLiteral(encoded), Expr::IntegerLiteral(-1)],
        ..super::FunctionCall::default()
    }))))
}

pub(super) type WindowSpec = (Vec<Expr>, Vec<OrderExpr>, Option<WindowFrame>);
pub(super) type NamedWindows = HashMap<String, WindowSpec>;

thread_local! {
    static ACTIVE_NAMED_WINDOWS: RefCell<Option<NamedWindows>> = const { RefCell::new(None) };
}

struct RestoreNamedWindows(Option<NamedWindows>);

impl Drop for RestoreNamedWindows {
    fn drop(&mut self) {
        ACTIVE_NAMED_WINDOWS.with(|active| *active.borrow_mut() = self.0.take());
    }
}

pub(super) fn with_named_windows<R>(windows: &NamedWindows, parse: impl FnOnce() -> R) -> R {
    let previous = ACTIVE_NAMED_WINDOWS.with(|active| active.borrow_mut().replace(windows.clone()));
    let _restore = RestoreNamedWindows(previous);
    parse()
}

pub(super) fn parse_named_windows(raw: &str) -> Result<NamedWindows, SqlError> {
    let mut windows = NamedWindows::new();
    for definition in split_csv(raw) {
        let (name_raw, specification_raw) = split_top_level(definition, " as")
            .ok_or_else(|| SqlError::syntax("WINDOW definitions require AS".into()))?;
        let name = parse_window_name(name_raw.trim())?;
        if windows.contains_key(&name) {
            return Err(SqlError::syntax(format!(
                "window \"{name}\" is defined more than once"
            )));
        }
        let specification = strip_parentheses(specification_raw.trim()).ok_or_else(|| {
            SqlError::syntax(format!("WINDOW definition \"{name}\" requires parentheses"))
        })?;
        let parsed = parse_window_spec_with_named_windows(specification, &windows)?;
        windows.insert(name, parsed);
    }
    Ok(windows)
}

fn parse_window_name(raw: &str) -> Result<String, SqlError> {
    let path =
        crate::column_identifier::ColumnIdentifierPath::parse_sql(raw).map_err(SqlError::new)?;
    if path.is_qualified() {
        return Err(SqlError::syntax(
            "window names cannot be schema-qualified".into(),
        ));
    }
    Ok(path.declared_name())
}

fn parse_window_spec_with_named_windows(
    raw: &str,
    named_windows: &NamedWindows,
) -> Result<WindowSpec, SqlError> {
    let uncommented = super::lexical::without_comments(raw);
    let raw = super::lexical::trim_separators(&uncommented);
    if raw.is_empty() {
        return Ok((Vec::new(), Vec::new(), None));
    }

    let first = raw.split_whitespace().next().unwrap_or_default();
    if matches!(
        first.to_ascii_lowercase().as_str(),
        "partition" | "order" | "rows" | "range" | "groups"
    ) {
        return window_frame::require_groups_order(window_frame::parse_window_spec(raw)?);
    }

    let name = parse_window_name(first)?;
    let base = named_windows
        .get(&name)
        .cloned()
        .ok_or_else(|| SqlError::new(format!("window \"{name}\" does not exist")))?;
    if base.2.is_some() {
        return Err(SqlError::syntax(format!(
            "cannot copy window \"{name}\" because it has a frame clause"
        )));
    }
    let rest = super::lexical::trim_separators(&raw[first.len()..]);
    if rest.is_empty() {
        return Ok(base);
    }
    let extension = window_frame::parse_window_spec(rest)?;
    window_frame::require_groups_order(inherit_window_spec(base, extension)?)
}

fn inherit_window_spec(base: WindowSpec, extension: WindowSpec) -> Result<WindowSpec, SqlError> {
    let (base_partition, base_order, base_frame) = base;
    let (extension_partition, extension_order, extension_frame) = extension;
    if base_frame.is_some() {
        return Err(SqlError::syntax(
            "cannot copy a window that already has a frame clause".into(),
        ));
    }
    if !extension_partition.is_empty() {
        return Err(SqlError::syntax(
            "cannot add PARTITION BY to an inherited window".into(),
        ));
    }
    if !base_order.is_empty() && !extension_order.is_empty() {
        return Err(SqlError::syntax(
            "cannot override ORDER BY in an inherited window".into(),
        ));
    }

    Ok((
        if extension_partition.is_empty() {
            base_partition
        } else {
            extension_partition
        },
        if extension_order.is_empty() {
            base_order
        } else {
            extension_order
        },
        base_frame.or(extension_frame),
    ))
}

pub(super) fn parse_query_source(input: &str) -> Result<QuerySource, SqlError> {
    let raw = super::lexical::trim_separators(input);
    parse_query_source_body(raw).map_err(|error| error.within(input, raw))
}

fn parse_query_source_body(raw: &str) -> Result<QuerySource, SqlError> {
    // A top-level comma is a cross join that binds more loosely than any JOIN.
    let items = super::expr::split_csv(raw);
    if items.len() > 1 {
        let mut items = items.into_iter();
        let first = items.next().unwrap_or_default();
        let mut source = parse_query_source(first).map_err(|error| error.within(raw, first))?;
        for item in items {
            source = QuerySource::Join {
                left: Box::new(source),
                right: Box::new(parse_query_source(item).map_err(|error| error.within(raw, item))?),
                kind: JoinKind::Cross,
                on: Expr::BoolLiteral(true),
                using: Vec::new(),
            };
        }
        return Ok(source);
    }
    if let Some(mut join) = rightmost_join(raw) {
        let left = raw[..join.position].trim();
        if trailing_join_without_condition(left).is_some() {
            join = leftmost_join(raw).unwrap_or(join);
        }
        let left = raw[..join.position].trim();
        let right = raw[join.end..].trim();
        return match join.kind {
            SourceJoinKind::OuterApply => parse_apply_source(raw, left, right, true),
            SourceJoinKind::CrossApply => parse_apply_source(raw, left, right, false),
            SourceJoinKind::Join(kind) if kind == JoinKind::Cross => Ok(QuerySource::Join {
                left: Box::new(parse_query_source(left).map_err(|error| error.within(raw, left))?),
                right: Box::new(
                    parse_query_source(right).map_err(|error| error.within(raw, right))?,
                ),
                kind,
                on: Expr::BoolLiteral(true),
                using: Vec::new(),
            }),
            SourceJoinKind::Join(kind) => parse_join_source(raw, left, right, kind),
        };
    }

    parse_single_query_source(raw)
}

#[cfg(test)]
mod window_aggregate_tests {
    use super::{parse_window_function_with_named_windows, NamedWindows};

    #[test]
    fn should_reject_unsupported_modifiers_on_window_aggregates() {
        // Arrange
        let distinct =
            "SUM(DISTINCT n) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)";
        let ordered =
            "SUM(n ORDER BY n) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)";

        // Act
        let distinct_error =
            parse_window_function_with_named_windows(distinct, &NamedWindows::new())
                .expect_err("DISTINCT is pending");
        let ordered_error = parse_window_function_with_named_windows(ordered, &NamedWindows::new())
            .expect_err("aggregate-local ordering is pending");

        // Assert
        assert_eq!(distinct_error.kind(), crate::SqlErrorKind::Unsupported);
        assert_eq!(ordered_error.kind(), crate::SqlErrorKind::Unsupported);
    }

    #[test]
    fn should_reject_arguments_given_percent_rank_and_cume_dist_window_functions() {
        // Arrange
        let percent_rank = "percent_rank(1) OVER (ORDER BY id)";
        let cume_dist = "cume_dist(1) OVER (ORDER BY id)";

        // Act
        let percent_rank_error =
            parse_window_function_with_named_windows(percent_rank, &NamedWindows::new())
                .expect_err("percent_rank takes no arguments");
        let cume_dist_error =
            parse_window_function_with_named_windows(cume_dist, &NamedWindows::new())
                .expect_err("cume_dist takes no arguments");

        // Assert
        assert_eq!(percent_rank_error.kind(), crate::SqlErrorKind::Syntax);
        assert_eq!(cume_dist_error.kind(), crate::SqlErrorKind::Syntax);
    }
}

#[cfg(test)]
#[path = "query_source_tests.rs"]
mod query_source_tests;

#[derive(Clone, Copy)]
enum SourceJoinKind {
    OuterApply,
    CrossApply,
    Join(JoinKind),
}

#[derive(Clone, Copy)]
struct SourceJoinMatch {
    position: usize,
    end: usize,
    kind: SourceJoinKind,
}

fn rightmost_join(raw: &str) -> Option<SourceJoinMatch> {
    let candidates = [
        ("outer apply", SourceJoinKind::OuterApply),
        ("cross apply", SourceJoinKind::CrossApply),
        ("full outer join", SourceJoinKind::Join(JoinKind::Full)),
        ("full join", SourceJoinKind::Join(JoinKind::Full)),
        ("right outer join", SourceJoinKind::Join(JoinKind::Right)),
        ("right join", SourceJoinKind::Join(JoinKind::Right)),
        ("left outer join", SourceJoinKind::Join(JoinKind::Left)),
        ("left join", SourceJoinKind::Join(JoinKind::Left)),
        ("cross join", SourceJoinKind::Join(JoinKind::Cross)),
        ("inner join", SourceJoinKind::Join(JoinKind::Inner)),
        ("join", SourceJoinKind::Join(JoinKind::Inner)),
    ];
    let mut rightmost = None;
    for (token, kind) in candidates {
        let mut start = 0;
        while let Some((position, end)) =
            super::clauses::find_top_level_keyword_span(raw, start, token)
        {
            let candidate = SourceJoinMatch {
                position,
                end,
                kind,
            };
            if rightmost.is_none_or(|current: SourceJoinMatch| {
                end > current.end || (end == current.end && position < current.position)
            }) {
                rightmost = Some(candidate);
            }
            start = end;
        }
    }
    rightmost
}

fn leftmost_join(raw: &str) -> Option<SourceJoinMatch> {
    collect_join_matches(raw)
        .into_iter()
        .min_by_key(|join_match| (join_match.position, join_match.end))
}

fn collect_join_matches(raw: &str) -> Vec<SourceJoinMatch> {
    let candidates = [
        ("outer apply", SourceJoinKind::OuterApply),
        ("cross apply", SourceJoinKind::CrossApply),
        ("full outer join", SourceJoinKind::Join(JoinKind::Full)),
        ("full join", SourceJoinKind::Join(JoinKind::Full)),
        ("right outer join", SourceJoinKind::Join(JoinKind::Right)),
        ("right join", SourceJoinKind::Join(JoinKind::Right)),
        ("left outer join", SourceJoinKind::Join(JoinKind::Left)),
        ("left join", SourceJoinKind::Join(JoinKind::Left)),
        ("cross join", SourceJoinKind::Join(JoinKind::Cross)),
        ("inner join", SourceJoinKind::Join(JoinKind::Inner)),
        ("join", SourceJoinKind::Join(JoinKind::Inner)),
    ];
    let mut matches = Vec::new();
    for (token, kind) in candidates {
        let mut start = 0;
        while let Some((position, end)) =
            super::clauses::find_top_level_keyword_span(raw, start, token)
        {
            matches.push(SourceJoinMatch {
                position,
                end,
                kind,
            });
            start = end;
        }
    }
    matches
}

fn trailing_join_without_condition(raw: &str) -> Option<SourceJoinMatch> {
    let join = collect_join_matches(raw)
        .into_iter()
        .max_by_key(|join_match| join_match.end)?;
    let tail = &raw[join.end..];
    let conditional = matches!(
        join.kind,
        SourceJoinKind::Join(JoinKind::Inner | JoinKind::Left | JoinKind::Right | JoinKind::Full)
    );
    (conditional
        && split_last_top_level(tail, " on ").is_none()
        && split_last_top_level(tail, " using ").is_none())
    .then_some(join)
}

fn parse_join_source(
    parent: &str,
    left: &str,
    right: &str,
    kind: JoinKind,
) -> Result<QuerySource, SqlError> {
    let on_clause = split_last_top_level(right, " on ");
    let using_clause = split_last_top_level(right, " using ");
    let (right, on, using) = match (on_clause, using_clause) {
        (_, Some((source, fields)))
            if on_clause.is_none_or(|(on_source, _)| source.len() < on_source.len()) =>
        {
            let using =
                parse_join_using_fields(fields).map_err(|error| error.within(parent, fields))?;
            if !matches!(kind, JoinKind::Inner | JoinKind::Left) {
                let start = super::lexical::separator_end(right, source.len());
                return Err(
                    SqlError::unsupported("USING requires an INNER or LEFT JOIN".into())
                        .with_position(start)
                        .with_guidance(
                            "Cassie supports USING on INNER JOIN and LEFT JOIN.",
                            "Use an explicit ON equality predicate for RIGHT or FULL JOIN.",
                        )
                        .within(parent, right),
                );
            }

            (source, Expr::BoolLiteral(true), using)
        }
        (Some((source, on)), _) => (source, parse_expression(on)?, Vec::new()),
        (None, _) => return Err(SqlError::new("JOIN requires ON predicate".into())),
    };
    Ok(QuerySource::Join {
        left: Box::new(parse_query_source(left).map_err(|error| error.within(parent, left))?),
        right: Box::new(parse_query_source(right).map_err(|error| error.within(parent, right))?),
        kind,
        on,
        using,
    })
}

fn split_last_top_level<'a>(raw: &'a str, token: &str) -> Option<(&'a str, &'a str)> {
    let mut start = 0;
    let mut selected = None;
    while let Some((position, end)) = super::clauses::find_top_level_keyword_span(raw, start, token)
    {
        selected = Some((&raw[..position], &raw[end..]));
        start = end;
    }
    selected
}

pub(super) fn contains_join_using(source: &QuerySource) -> bool {
    match source {
        QuerySource::Join {
            left, right, using, ..
        } => !using.is_empty() || contains_join_using(left) || contains_join_using(right),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            contains_join_using(source)
        }
        _ => false,
    }
}

fn parse_join_using_fields(raw: &str) -> Result<Vec<String>, SqlError> {
    let list = super::clauses::strip_parentheses(raw).ok_or_else(|| {
        SqlError::syntax("JOIN USING requires a parenthesized column list".into())
    })?;
    let mut fields = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for field in super::expr::split_csv(list) {
        let field = super::lexical::trim_separators(field);
        if !field.starts_with('"') {
            let mut token = field.chars();
            let valid_start = token.next().is_some_and(|first| {
                first.is_ascii_alphabetic()
                    || first == '_'
                    || (!first.is_ascii() && super::lexical::identifier_character(first))
            });
            if !valid_start || !token.all(super::lexical::identifier_character) {
                return Err(SqlError::syntax(
                    "JOIN USING requires column identifiers".into(),
                ));
            }
        }
        let field = super::schema::parse_column_reference(field)
            .map_err(|error| SqlError::syntax(error.to_string()))?;
        if field.is_empty() {
            return Err(SqlError::syntax(
                "JOIN USING column list cannot contain an empty item".into(),
            ));
        }
        if !seen.insert(field.clone()) {
            return Err(SqlError::diagnostic(
                "42701",
                format!(r#"column name "{field}" appears more than once in USING clause"#),
            ));
        }
        fields.push(field);
    }
    if fields.is_empty() {
        return Err(SqlError::syntax(
            "JOIN USING column list cannot be empty".into(),
        ));
    }
    Ok(fields)
}

fn parse_apply_source(
    parent: &str,
    left: &str,
    right: &str,
    outer: bool,
) -> Result<QuerySource, SqlError> {
    let left = parse_query_source(left).map_err(|error| error.within(parent, left))?;
    let right = mark_source_lateral(
        parse_query_source(right).map_err(|error| error.within(parent, right))?,
    );

    Ok(QuerySource::Join {
        left: Box::new(left),
        right: Box::new(right),
        kind: if outer {
            JoinKind::Left
        } else {
            JoinKind::Cross
        },
        on: Expr::BoolLiteral(true),
        using: Vec::new(),
    })
}

pub(super) fn mark_source_lateral(source: QuerySource) -> QuerySource {
    match source {
        QuerySource::Subquery { alias, select, .. } => QuerySource::Subquery {
            alias,
            select,
            lateral: true,
        },
        QuerySource::Join {
            left,
            right,
            kind,
            on,
            using,
        } => QuerySource::Join {
            left,
            right: Box::new(mark_source_lateral(*right)),
            kind,
            on,
            using,
        },
        QuerySource::TableFunction {
            name,
            function,
            with_ordinality,
            form,
            ..
        } => QuerySource::TableFunction {
            name,
            function,
            lateral: true,
            with_ordinality,
            form,
        },
        other => other,
    }
}

pub(super) fn parse_single_query_source(input: &str) -> Result<QuerySource, SqlError> {
    let raw = super::lexical::trim_separators(input);
    if raw.is_empty() {
        return Err(SqlError::new("missing collection in FROM".into()));
    }

    let lateral_end = super::lexical::pattern_end(raw, 0, "lateral");
    let lateral = lateral_end.is_some();
    let raw = lateral_end.map_or(raw, |end| super::lexical::trim_separators(&raw[end..]));

    if raw.starts_with('(') {
        return parse_parenthesized_query_source(raw, lateral)
            .map_err(|error| error.within(input, raw));
    }

    parse_non_subquery_source(raw, lateral)
}

fn parse_parenthesized_query_source(raw: &str, lateral: bool) -> Result<QuerySource, SqlError> {
    let close = matching_closing_paren(raw)
        .ok_or_else(|| SqlError::new("invalid FROM subquery syntax".into()))?;
    let subquery_sql = &raw[1..close];
    let alias_raw = super::lexical::trim_separators(&raw[close + 1..]);
    if !super::expr::is_query(subquery_sql, 0) {
        return parse_grouped_join(raw, subquery_sql, alias_raw, lateral);
    }
    let alias = super::lexical::pattern_end(alias_raw, 0, "as").map_or(alias_raw, |end| {
        super::lexical::trim_separators(&alias_raw[end..])
    });
    let parsed = parse_decoded_child(raw, subquery_sql)?;
    let QueryStatement::Select(select) = parsed.statement else {
        return Err(SqlError::new(
            "FROM subquery must be a SELECT statement".into(),
        ));
    };
    if matches!(select.source, QuerySource::Values { .. })
        && select.ctes.is_empty()
        && select.order.is_empty()
        && select.limit.is_none()
        && select.offset.is_none()
        && select.set.is_none()
    {
        if lateral {
            return Err(SqlError::unsupported(
                "lateral VALUES is not yet supported".into(),
            ));
        }
        return relation_alias::parse(select.source, alias_raw);
    }
    if alias.contains('(') || alias.starts_with('"') {
        return relation_alias::parse(
            QuerySource::Subquery {
                alias: "__derived_query".to_string(),
                select,
                lateral,
            },
            alias_raw,
        );
    }
    if alias.is_empty() {
        return Ok(QuerySource::Subquery {
            alias: "__derived_query".to_owned(),
            select,
            lateral,
        });
    }
    if alias.split_whitespace().count() != 1 {
        return Err(SqlError::new("invalid FROM subquery alias".into()));
    }

    Ok(QuerySource::Subquery {
        alias: super::identifiers::normalize_identifier(alias)?,
        select,
        lateral,
    })
}

/// Parentheses around a join only group it.
fn parse_grouped_join(
    raw: &str,
    join_sql: &str,
    tail: &str,
    lateral: bool,
) -> Result<QuerySource, SqlError> {
    let source = parse_query_source(join_sql).map_err(|error| error.within(raw, join_sql))?;
    // A comma list is not a join that parentheses can group.
    if lateral || !matches!(source, QuerySource::Join { .. }) || split_csv(join_sql).len() > 1 {
        return Err(SqlError::syntax(
            "only a join or a subquery can stand in parentheses in FROM".into(),
        ));
    }
    if !tail.is_empty() {
        return Err(SqlError::unsupported(
            "an alias for a parenthesized join is not supported".into(),
        ));
    }
    Ok(source)
}

fn parse_non_subquery_source(raw: &str, lateral: bool) -> Result<QuerySource, SqlError> {
    if let Some(source) = graph_table_source::parse(raw, lateral)? {
        return Ok(source);
    }
    if let Some(source) = set_function_source::parse(raw)? {
        return Ok(source);
    }
    if let Some(source) = parse_jsonpath_table_function(raw, lateral)? {
        return Ok(source);
    }
    if let Some(sample) = super::clauses::find_top_level_keyword_span(raw, 0, "tablesample") {
        return query_table_sample::parse_sampled_source(raw, sample);
    }
    if let Some(open) = raw.find('(') {
        if crate::registry::functions::is_catalog_table(raw[..open].trim()) {
            let close = super::lexical::matching_paren(raw, open)
                .ok_or_else(|| SqlError::new("invalid catalog table-function call".into()))?;
            let function = parse_function(&raw[..=close])?
                .ok_or_else(|| SqlError::new("invalid catalog table-function call".into()))?;
            let name = function.name.to_ascii_lowercase();
            let lateral = lateral
                || crate::registry::functions::is_options_table(&name)
                || crate::registry::functions::is_identify_object(&name)
                || crate::registry::functions::graph_types::is_table_function(&name)
                || crate::registry::functions::graph_weighted::is_weighted_paths(&name);
            return relation_alias::parse(
                QuerySource::TableFunction {
                    name,
                    function,
                    lateral,
                    with_ordinality: false,
                    form: None,
                },
                &raw[close + 1..],
            );
        }
    }

    if let Some(open) = raw.find('(') {
        // The arguments of a call follow its name. `t AS a(x)` lists columns,
        // and the parenthesis may stand in a quoted name.
        let is_call = parse_relation_path_prefix(&raw[..open])
            .is_ok_and(|(_, rest)| super::lexical::trim_separators(rest).is_empty());
        if !is_call {
            let (path, rest) = parse_relation_path_prefix(raw)?;
            return relation_alias::parse(QuerySource::Collection(path), rest);
        }
        let close = super::lexical::matching_paren(raw, open)
            .ok_or_else(|| SqlError::new("invalid function call in FROM".into()))?;
        let function = parse_function(&raw[..=close])?
            .ok_or_else(|| SqlError::new("invalid function call in FROM".into()))?;
        let name = function.name.clone();
        let tail = super::lexical::trim_separators(&raw[close + 1..]);
        let ordinal_end = super::lexical::pattern_end(tail, 0, "with ordinality");
        let with_ordinality = ordinal_end.is_some();
        let tail = ordinal_end.map_or(tail, |end| super::lexical::trim_separators(&tail[end..]));
        let source = QuerySource::TableFunction {
            name: name.clone(),
            function,
            lateral: true,
            with_ordinality,
            form: None,
        };
        let aliased = relation_alias::parse(source, tail)?;
        if matches!(aliased, QuerySource::Aliased { .. }) {
            return Ok(aliased);
        }
        let alias = name.rsplit('.').next().unwrap_or(&name).to_owned();
        return Ok(QuerySource::Aliased {
            source: Box::new(aliased),
            alias: alias.clone(),
            column_aliases: if alias.eq_ignore_ascii_case("pg_show_all_settings") {
                // It returns records, whose columns keep their names.
                Vec::new()
            } else if with_ordinality {
                vec![alias, "ordinality".to_owned()]
            } else {
                vec![alias]
            },
        });
    }

    let (path, rest) = parse_relation_path_prefix(raw)?;
    relation_alias::parse(QuerySource::Collection(path), rest)
}

fn parse_jsonpath_table_function(
    raw: &str,
    lateral: bool,
) -> Result<Option<QuerySource>, SqlError> {
    let Some(open) = raw.find('(') else {
        return Ok(None);
    };
    let name = raw[..open].trim().to_ascii_lowercase();
    if !matches!(name.as_str(), "jsonb_path_query" | "jsonb_path_query_tz") {
        return Ok(None);
    }
    let close = super::lexical::matching_paren(raw, open)
        .ok_or_else(|| SqlError::new("invalid JSONPATH table-function call".into()))?;
    let function = parse_function(&raw[..=close])?
        .ok_or_else(|| SqlError::new("invalid JSONPATH table-function call".into()))?;
    relation_alias::parse(
        QuerySource::TableFunction {
            name,
            function,
            lateral,
            with_ordinality: false,
            form: None,
        },
        &raw[close + 1..],
    )
    .map(Some)
}

pub(super) fn matching_closing_paren(raw: &str) -> Option<usize> {
    super::lexical::matching_paren(raw, 0)
}

pub(super) fn parse_parenthesized_prefix(raw: &str) -> Option<(String, &str)> {
    let raw = super::lexical::trim_separators(raw);
    let close = super::lexical::matching_paren(raw, 0)?;
    Some((raw[1..close].to_string(), &raw[close + 1..]))
}
