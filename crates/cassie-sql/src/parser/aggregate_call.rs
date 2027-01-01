//! Function-call structure, including aggregate-local query clauses.

use super::expr::{parse_expression, parse_order_by, split_csv};
use super::{lexical, FunctionCall, SqlError};
use crate::ast::AggregateQuantifier;
use std::borrow::Cow;

#[path = "text_call.rs"]
mod text_call;

pub(super) fn parse_function(raw: &str) -> Result<Option<FunctionCall>, SqlError> {
    parse_function_with_ordered_set_validation(raw, true)
}

pub(super) fn parse_function_for_window(raw: &str) -> Result<Option<FunctionCall>, SqlError> {
    parse_function_with_ordered_set_validation(raw, false)
}

/// Aggregates are recognised by their bare name, so `pg_catalog.count` is `count`.
fn without_aggregate_schema(name: &str) -> &str {
    name.get(..11)
        .filter(|prefix| prefix.eq_ignore_ascii_case("pg_catalog."))
        .map(|_| &name[11..])
        .filter(|local| crate::registry::functions::is_aggregate_function(local))
        .unwrap_or(name)
}

/// The keywords of PostgreSQL 19 that cannot name a function without quotes and
/// for which it has no function either. A quoted one stays an unknown function,
/// so it must not turn into the syntax of that name.
const SYNTAX_NAMES: [&str; 123] = [
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "between",
    "bigint",
    "boolean",
    "both",
    "case",
    "cast",
    "character",
    "check",
    "coalesce",
    "collate",
    "column",
    "constraint",
    "create",
    "current_catalog",
    "current_date",
    "current_role",
    "current_time",
    "current_timestamp",
    "dec",
    "decimal",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "exists",
    "false",
    "fetch",
    "float",
    "for",
    "foreign",
    "from",
    "grant",
    "greatest",
    "group",
    "grouping",
    "having",
    "in",
    "initially",
    "inout",
    "int",
    "integer",
    "intersect",
    "into",
    "json_array",
    "json_arrayagg",
    "json_exists",
    "json_objectagg",
    "json_query",
    "json_scalar",
    "json_serialize",
    "json_table",
    "json_value",
    "lateral",
    "leading",
    "least",
    "limit",
    "localtime",
    "localtimestamp",
    "merge_action",
    "national",
    "nchar",
    "none",
    "not",
    "null",
    "nullif",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "out",
    "placing",
    "precision",
    "primary",
    "real",
    "references",
    "returning",
    "row",
    "select",
    "setof",
    "smallint",
    "some",
    "symmetric",
    "table",
    "then",
    "to",
    "trailing",
    "treat",
    "trim",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "values",
    "variadic",
    "when",
    "where",
    "window",
    "with",
    "xmlattributes",
    "xmlconcat",
    "xmlelement",
    "xmlforest",
    "xmlnamespaces",
    "xmlparse",
    "xmlpi",
    "xmlroot",
    "xmlserialize",
    "xmltable",
];

/// A function name without quotes that it does not need: `"substring"`, as
/// `pg_dump` writes it, is `substring`.
fn without_needless_quotes(name: &str) -> Cow<'_, str> {
    if !name.contains('"') {
        return Cow::Borrowed(name);
    }
    let parts = name.split('.').map(|part| {
        let part = lexical::trim_separators(part);
        part.strip_prefix('"')
            .and_then(|part| part.strip_suffix('"'))
            .filter(|plain| {
                plain.starts_with(|first: char| first.is_ascii_lowercase() || first == '_')
                    && plain.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                    && !SYNTAX_NAMES.contains(plain)
            })
            .unwrap_or(part)
    });
    Cow::Owned(parts.collect::<Vec<_>>().join("."))
}

fn parse_function_with_ordered_set_validation(
    raw: &str,
    validate_ordered_set: bool,
) -> Result<Option<FunctionCall>, SqlError> {
    let Some((open, _)) = super::clauses::find_top_level_keyword_span(raw, 0, "(") else {
        return Ok(None);
    };
    let written = without_needless_quotes(lexical::trim_separators(&raw[..open]));
    let name = without_aggregate_schema(&written);
    if name.is_empty() {
        return Ok(None);
    }
    if name.eq_ignore_ascii_case("some") {
        return Err(SqlError::syntax(format!(
            "syntax error at or near \"{name}\""
        )));
    }
    let close = lexical::matching_paren(raw, open)
        .ok_or_else(|| SqlError::syntax("unterminated function call".into()))?;
    let tail = lexical::trim_separators(&raw[close + 1..]);
    let (within_group, tail) = parse_within_group(tail)?;
    let has_within_group = !within_group.is_empty();
    let filter = if tail.is_empty() {
        None
    } else {
        Some(Box::new(parse_filter(tail)?))
    };
    let mut body = lexical::trim_separators(&raw[open + 1..close]);
    if let Some(function) = parse_selected_sql_json(name, body, tail)? {
        return Ok(Some(function));
    }
    let quantifier = if let Some(end) = lexical::pattern_end(body, 0, "distinct") {
        body = lexical::trim_separators(&body[end..]);
        if body.is_empty() || body == "*" {
            return Err(SqlError::syntax(
                "DISTINCT requires aggregate arguments".into(),
            ));
        }
        AggregateQuantifier::Distinct
    } else if let Some(end) = lexical::pattern_end(body, 0, "all") {
        body = lexical::trim_separators(&body[end..]);
        if body.is_empty() || body == "*" {
            return Err(SqlError::syntax("ALL requires aggregate arguments".into()));
        }
        AggregateQuantifier::All
    } else {
        AggregateQuantifier::Default
    };
    if name.eq_ignore_ascii_case("json_array") && super::schema::starts_with_keyword(body, "select")
    {
        if !tail.is_empty() {
            return Err(SqlError::syntax(
                "JSON_ARRAY query input does not accept aggregate clauses".into(),
            ));
        }
        return Ok(Some(FunctionCall {
            name: name.to_owned(),
            args: vec![parse_expression(&format!("ARRAY({body})"))?],
            ..FunctionCall::default()
        }));
    }
    let (args_raw, aggregate_order_by) = split_aggregate_order(body)?;
    if has_within_group && !aggregate_order_by.is_empty() {
        return Err(SqlError::syntax(
            "WITHIN GROUP calls cannot also have aggregate-local ORDER BY".into(),
        ));
    }
    let order_by = if has_within_group {
        within_group
    } else {
        aggregate_order_by
    };
    let (resolved_name, args) = parse_arguments(name, args_raw)?;
    if !order_by.is_empty() && lexical::trim_separators(args_raw) == "*" {
        return Err(SqlError::syntax(
            "aggregate star does not accept ORDER BY".into(),
        ));
    }
    if validate_ordered_set {
        validate_ordered_set_call(
            &resolved_name,
            &args,
            quantifier,
            has_within_group,
            &order_by,
        )?;
    }
    Ok(Some(FunctionCall {
        name: resolved_name,
        args,
        quantifier,
        filter,
        order_by,
    }))
}

fn split_aggregate_order(body: &str) -> Result<(&str, Vec<super::OrderExpr>), SqlError> {
    let Some((position, end)) = super::clauses::find_top_level_keyword_span(body, 0, "order by")
    else {
        return Ok((body, Vec::new()));
    };
    let order = lexical::trim_separators(&body[end..]);
    if order.is_empty() {
        return Err(SqlError::syntax("aggregate ORDER BY requires keys".into()));
    }
    Ok((&body[..position], parse_order_by(order)?))
}

fn parse_arguments(name: &str, raw: &str) -> Result<(String, Vec<super::Expr>), SqlError> {
    if let Some(arguments) = parse_variadic_json_path_arguments(name, raw)? {
        return Ok((name.to_owned(), arguments));
    }
    if let Some(arguments) = super::graph_weighted_call::arguments(name, raw)? {
        return Ok((name.to_owned(), arguments));
    }
    if let Some(call) = super::pattern_function_call::arguments(name, raw)? {
        return Ok(call);
    }
    if let Some(call) = text_call::arguments(name, raw)? {
        return Ok(call);
    }
    let arguments = if name.eq_ignore_ascii_case("json_array")
        && super::schema::starts_with_keyword(raw, "select")
    {
        vec![parse_expression(&format!("ARRAY({raw})"))?]
    } else if lexical::trim_separators(raw).is_empty() {
        Vec::new()
    } else {
        split_csv(raw)
            .into_iter()
            .map(|argument| {
                if lexical::trim_separators(argument).is_empty() {
                    return Err(SqlError::syntax("missing function argument".into()));
                }
                let argument = lexical::trim_separators(argument);
                if let Some(end) = lexical::pattern_end(argument, 0, "variadic") {
                    let array = lexical::trim_separators(&argument[end..]);
                    if array.is_empty() {
                        return Err(SqlError::syntax(
                            "VARIADIC requires an array argument".into(),
                        ));
                    }
                    return Ok(super::Expr::Function(Box::new(super::FunctionCall {
                        name: crate::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION.into(),
                        args: vec![parse_expression(array)?],
                        ..super::FunctionCall::default()
                    })));
                }
                parse_expression(argument)
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok((name.to_owned(), arguments))
}

fn parse_variadic_json_path_arguments(
    name: &str,
    raw: &str,
) -> Result<Option<Vec<super::Expr>>, SqlError> {
    let local_name = name.rsplit('.').next().unwrap_or(name);
    if !matches!(
        local_name.to_ascii_lowercase().as_str(),
        "json_extract_path"
            | "jsonb_extract_path"
            | "json_extract_path_text"
            | "jsonb_extract_path_text"
    ) {
        return Ok(None);
    }
    let arguments = split_csv(raw);
    let [document, path] = arguments.as_slice() else {
        return Ok(None);
    };
    let path = lexical::trim_separators(path);
    let Some(end) = lexical::pattern_end(path, 0, "variadic") else {
        return Ok(None);
    };
    let array = lexical::trim_separators(&path[end..]);
    if array.is_empty() {
        return Err(SqlError::syntax(
            "VARIADIC requires an array argument for JSON path extraction".into(),
        ));
    }
    let array = super::Expr::Function(Box::new(super::FunctionCall {
        name: crate::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION.into(),
        args: vec![parse_expression(array)?],
        ..super::FunctionCall::default()
    }));
    Ok(Some(vec![parse_expression(document)?, array]))
}

fn json_exists_policy(input: &str) -> Result<(&str, &'static str), SqlError> {
    let trimmed = lexical::trim_separators(input);
    let lower = trimmed.to_ascii_lowercase();
    let Some(position) = lower.rfind(" on error") else {
        return Ok((trimmed, "false"));
    };
    let prefix = lexical::trim_separators(&trimmed[..position]);
    for (word, policy) in [
        ("false", "false"),
        ("true", "true"),
        ("unknown", "unknown"),
        ("error", "error"),
    ] {
        if prefix
            .get(prefix.len().saturating_sub(word.len())..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(word))
            && prefix
                .get(..prefix.len().saturating_sub(word.len()))
                .is_some_and(|path| !path.trim_end().ends_with(word))
        {
            let path_end = prefix.len() - word.len();
            return Ok((lexical::trim_separators(&prefix[..path_end]), policy));
        }
    }
    Err(SqlError::syntax(
        "invalid JSON_EXISTS ON ERROR policy".into(),
    ))
}

fn parse_selected_sql_json(
    name: &str,
    body: &str,
    tail: &str,
) -> Result<Option<FunctionCall>, SqlError> {
    if name.eq_ignore_ascii_case("json_array") {
        if !tail.is_empty() {
            return Err(SqlError::syntax(
                "unexpected JSON_ARRAY constructor clause".into(),
            ));
        }
        let (body, returning_binary) = strip_json_array_returning(body)?;
        let (body, null_on_null) = strip_json_array_null_policy(body);
        let body = lexical::trim_separators(body);
        let args = if body.is_empty() {
            Vec::new()
        } else if super::schema::starts_with_keyword(body, "select") {
            vec![parse_expression(&format!("ARRAY({body})"))?]
        } else {
            split_csv(body)
                .into_iter()
                .map(parse_expression)
                .collect::<Result<Vec<_>, _>>()?
        };
        return Ok(Some(FunctionCall {
            name: match (returning_binary, null_on_null) {
                (false, true) => crate::ast::JSON_ARRAY_NULL_ON_NULL,
                (true, true) => crate::ast::JSONB_ARRAY_NULL_ON_NULL,
                (true, false) => crate::ast::JSONB_ARRAY_ABSENT_ON_NULL,
                (false, false) => "json_array",
            }
            .into(),
            args,
            ..FunctionCall::default()
        }));
    }
    if name.eq_ignore_ascii_case("json") {
        if !tail.is_empty() {
            return Err(SqlError::syntax(
                "unexpected JSON constructor clause".into(),
            ));
        }
        let (input, unique) = json_input_unique_policy(body);
        return Ok(Some(FunctionCall {
            name: "_cassie_json_input".into(),
            args: vec![parse_expression(input)?, super::Expr::BoolLiteral(unique)],
            ..FunctionCall::default()
        }));
    }
    if name.eq_ignore_ascii_case("json_exists") {
        if !tail.is_empty() {
            return Err(SqlError::syntax("unexpected JSON_EXISTS clause".into()));
        }
        let args = split_csv(body);
        let [document, path_and_policy] = args.as_slice() else {
            return Err(SqlError::syntax(
                "JSON_EXISTS expects document and path".into(),
            ));
        };
        let (path, policy) = json_exists_policy(path_and_policy)?;
        return Ok(Some(FunctionCall {
            name: "_cassie_json_exists".into(),
            args: vec![
                parse_expression(document)?,
                parse_expression(path)?,
                super::Expr::StringLiteral(policy.into()),
            ],
            ..FunctionCall::default()
        }));
    }
    Ok(None)
}

fn strip_json_array_returning(body: &str) -> Result<(&str, bool), SqlError> {
    let trimmed = lexical::trim_separators(body);
    if let Some(input) = lexical::strip_keyword_suffix(trimmed, "returning jsonb") {
        return Ok((lexical::trim_separators(input), true));
    }
    if let Some(input) = lexical::strip_keyword_suffix(trimmed, "returning json") {
        return Ok((lexical::trim_separators(input), false));
    }
    if super::clauses::find_top_level_keyword(trimmed, 0, "returning").is_some() {
        return Err(SqlError::syntax(
            "JSON_ARRAY RETURNING accepts JSON or JSONB".into(),
        ));
    }
    Ok((trimmed, false))
}

fn strip_json_array_null_policy(body: &str) -> (&str, bool) {
    let trimmed = lexical::trim_separators(body);
    if let Some(input) = lexical::strip_keyword_suffix(trimmed, " null on null") {
        return (lexical::trim_separators(input), true);
    }
    if let Some(input) = lexical::strip_keyword_suffix(trimmed, " absent on null") {
        return (lexical::trim_separators(input), false);
    }
    (trimmed, false)
}

fn json_input_unique_policy(input: &str) -> (&str, bool) {
    let trimmed = lexical::trim_separators(input);
    for (suffix, unique) in [(" with unique keys", true), (" without unique keys", false)] {
        if trimmed.to_ascii_lowercase().ends_with(suffix) {
            return (
                lexical::trim_separators(&trimmed[..trimmed.len() - suffix.len()]),
                unique,
            );
        }
    }
    (trimmed, false)
}

fn validate_ordered_set_call(
    name: &str,
    args: &[super::Expr],
    quantifier: AggregateQuantifier,
    has_within_group: bool,
    order_by: &[super::OrderExpr],
) -> Result<(), SqlError> {
    match crate::registry::functions::function(name).map(|metadata| metadata.id) {
        Some(
            crate::registry::functions::FunctionId::PercentileCont
            | crate::registry::functions::FunctionId::PercentileDisc,
        ) if !has_within_group || order_by.len() != 1 => {
            return Err(SqlError::syntax(
                "percentile aggregates require one WITHIN GROUP ORDER BY key".into(),
            ));
        }
        Some(crate::registry::functions::FunctionId::Mode)
            if !has_within_group || !args.is_empty() || order_by.len() != 1 =>
        {
            return Err(SqlError::syntax(
                "mode requires no direct arguments and one WITHIN GROUP ORDER BY key".into(),
            ));
        }
        Some(
            crate::registry::functions::FunctionId::Rank
            | crate::registry::functions::FunctionId::DenseRank
            | crate::registry::functions::FunctionId::PercentRank
            | crate::registry::functions::FunctionId::CumeDist,
        ) if !has_within_group || args.is_empty() || args.len() != order_by.len() => {
            return Err(SqlError::syntax(
                "hypothetical-set aggregates require matching direct arguments and WITHIN GROUP ORDER BY keys".into(),
            ));
        }
        Some(
            crate::registry::functions::FunctionId::Mode
            | crate::registry::functions::FunctionId::Rank
            | crate::registry::functions::FunctionId::DenseRank
            | crate::registry::functions::FunctionId::PercentRank
            | crate::registry::functions::FunctionId::CumeDist,
        ) if quantifier != AggregateQuantifier::Default => {
            return Err(SqlError::syntax(
                "DISTINCT and ALL are not supported for ordered-set aggregates".into(),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn parse_within_group(raw: &str) -> Result<(Vec<super::OrderExpr>, &str), SqlError> {
    let Some(end) = lexical::pattern_end(raw, 0, "within group") else {
        return Ok((Vec::new(), raw));
    };
    let body = lexical::trim_separators(&raw[end..]);
    let close = lexical::matching_paren(body, 0)
        .ok_or_else(|| SqlError::syntax("WITHIN GROUP requires a parenthesized clause".into()))?;
    let clause = lexical::trim_separators(&body[1..close]);
    let order_end = lexical::pattern_end(clause, 0, "order by")
        .ok_or_else(|| SqlError::syntax("WITHIN GROUP requires ORDER BY".into()))?;
    let order = lexical::trim_separators(&clause[order_end..]);
    if order.is_empty() {
        return Err(SqlError::syntax(
            "WITHIN GROUP ORDER BY requires keys".into(),
        ));
    }
    Ok((
        parse_order_by(order)?,
        lexical::trim_separators(&body[close + 1..]),
    ))
}

fn parse_filter(raw: &str) -> Result<super::Expr, SqlError> {
    let end = lexical::pattern_end(raw, 0, "filter")
        .ok_or_else(|| SqlError::syntax("unexpected text after function call".into()))?;
    let body = lexical::trim_separators(&raw[end..]);
    let close = lexical::matching_paren(body, 0)
        .filter(|close| lexical::trim_separators(&body[close + 1..]).is_empty())
        .ok_or_else(|| SqlError::syntax("FILTER requires a parenthesized WHERE clause".into()))?;
    let body = lexical::trim_separators(&body[1..close]);
    let end = lexical::pattern_end(body, 0, "where")
        .ok_or_else(|| SqlError::syntax("FILTER requires WHERE".into()))?;
    let predicate = lexical::trim_separators(&body[end..]);
    if predicate.is_empty() {
        return Err(SqlError::syntax("FILTER requires a predicate".into()));
    }
    super::window_scope::refused("in FILTER", || parse_expression(predicate))
}

#[cfg(test)]
mod tests {
    use super::parse_function;
    use crate::ast::{Expr, FunctionCall, NullsOrder, SortDirection};

    /// Refs #2771.
    #[test]
    fn should_read_quoted_function_names_like_plain_ones() {
        // Arrange
        let calls = [
            "\"substring\"('abc', 1, 1)",
            "pg_catalog.\"upper\"('a')",
            "\"pg_catalog\".\"count\"(*)",
            "\"Upper\"('a')",
            "\"two words\"('a')",
            "\"coalesce\"(1, 2)",
            "\"current_date\"()",
            "\"current_role\"()",
            "\"json_array\"(1)",
            "\"some\"(1)",
        ];

        // Act
        let names = calls.map(|sql| {
            parse_function(sql)
                .expect("valid call")
                .expect("function")
                .name
        });

        // Assert
        assert_eq!(
            names,
            [
                "substring",
                "pg_catalog.upper",
                "count",
                "\"Upper\"",
                "\"two words\"",
                "\"coalesce\"",
                "\"current_date\"",
                "\"current_role\"",
                "\"json_array\"",
                "\"some\"",
            ]
        );
    }

    #[test]
    fn should_retain_aggregate_clause_structure_given_distinct_filter_and_order_when_a_call_is_parsed(
    ) {
        // Arrange
        let sql = "SUM(DISTINCT amount ORDER BY amount DESC NULLS LAST) FILTER (WHERE included)";

        // Act
        let call = parse_function(sql)
            .expect("valid aggregate syntax")
            .expect("call");

        // Assert
        assert_eq!(call.name, "SUM");
        assert!(call.is_distinct());
        assert!(matches!(call.args.as_slice(), [Expr::Column(name)] if name == "amount"));
        assert!(matches!(call.filter.as_deref(), Some(Expr::Column(name)) if name == "included"));
        assert_eq!(call.order_by.len(), 1);
        assert!(matches!(call.order_by[0].direction, SortDirection::Desc));
        assert_eq!(call.order_by[0].nulls, Some(NullsOrder::Last));
    }

    #[test]
    fn should_parse_ordered_set_ordering_before_filter_given_a_percentile_call() {
        // Arrange
        let sql = "percentile_cont(0.25) WITHIN GROUP (ORDER BY amount DESC NULLS LAST) FILTER (WHERE included)";

        // Act
        let call = parse_function(sql)
            .expect("valid ordered-set aggregate syntax")
            .expect("function call");

        // Assert
        assert_eq!(call.name, "percentile_cont");
        assert!(
            matches!(
                call.args.as_slice(),
                [Expr::NumericLiteral(value)] if value == "0.25"
            ) || matches!(call.args.as_slice(), [Expr::NumberLiteral(value)] if value.to_bits() == 0.25_f64.to_bits())
        );
        assert!(matches!(call.filter.as_deref(), Some(Expr::Column(name)) if name == "included"));
        assert_eq!(call.order_by.len(), 1);
        assert!(matches!(call.order_by[0].expr, Expr::Column(ref name) if name == "amount"));
        assert!(matches!(call.order_by[0].direction, SortDirection::Desc));
        assert_eq!(call.order_by[0].nulls, Some(NullsOrder::Last));
    }

    #[test]
    fn should_parse_hypothetical_direct_arguments_against_each_ordering_key() {
        // Arrange
        let sql = "rank(2, 'gamma') WITHIN GROUP (ORDER BY score, label DESC NULLS FIRST)";

        // Act
        let call = parse_function(sql)
            .expect("valid hypothetical-set syntax")
            .expect("function call");

        // Assert
        assert_eq!(call.name, "rank");
        assert_eq!(call.args.len(), 2);
        assert_eq!(call.order_by.len(), 2);
        assert!(matches!(call.order_by[0].expr, Expr::Column(ref name) if name == "score"));
        assert!(matches!(call.order_by[1].expr, Expr::Column(ref name) if name == "label"));
        assert_eq!(call.order_by[1].nulls, Some(NullsOrder::First));
    }

    #[test]
    fn should_reject_hypothetical_calls_with_mismatched_arities() {
        // Arrange
        let sql = "rank(2, 'gamma') WITHIN GROUP (ORDER BY score)";

        // Act
        let rejected = parse_function(sql);

        // Assert
        assert_eq!(
            rejected
                .expect_err("each hypothetical direct argument needs an order key")
                .kind(),
            crate::SqlErrorKind::Syntax
        );
    }

    #[test]
    fn should_preserve_legacy_function_json_given_no_modifiers_when_old_definitions_are_loaded() {
        // Arrange
        let legacy = r#"{"name":"lower","args":[{"Column":"label"}]}"#;

        // Act
        let call: FunctionCall = serde_json::from_str(legacy).expect("legacy JSON definition");
        let encoded = serde_json::to_string(&call).expect("stable legacy JSON definition");
        let legacy_expression = r#"{"Function":{"name":"lower","args":[{"Column":"label"}]}}"#;
        let expression: Expr =
            serde_json::from_str(legacy_expression).expect("legacy boxed function expression");

        // Assert
        assert!(!call.has_modifiers());
        assert_eq!(encoded, legacy);
        assert_eq!(
            serde_json::to_string(&expression).expect("transparent function box"),
            legacy_expression
        );
    }

    #[test]
    fn should_preserve_quoted_clause_words_given_nested_arguments_when_aggregate_options_are_parsed(
    ) {
        // Arrange
        let sql = "COUNT(DISTINCT COALESCE($tag$FILTER (WHERE false), ORDER BY$tag$, 'x')) FILTER (WHERE TRUE)";

        // Act
        let call = parse_function(sql)
            .expect("quoted words remain atomic")
            .expect("call");

        // Assert
        assert!(call.is_distinct());
        assert!(call.order_by.is_empty());
        assert!(matches!(
            call.filter.as_deref(),
            Some(Expr::BoolLiteral(true))
        ));
        assert!(
            matches!(call.args.as_slice(), [Expr::Function(function)] if function.args.len() == 2)
        );
    }

    #[test]
    fn should_reject_star_ordering_given_a_count_call_when_a_valid_filter_control_is_preserved() {
        // Arrange
        let invalid = "COUNT(* ORDER BY amount)";

        // Act
        let rejected = parse_function(invalid);
        let control = parse_function("COUNT(*) FILTER (WHERE TRUE)");

        // Assert
        assert_eq!(
            rejected
                .expect_err("star cannot take aggregate ordering")
                .kind(),
            crate::SqlErrorKind::Syntax
        );
        let control = control.expect("star FILTER is valid").expect("count call");
        assert!(matches!(
            control.filter.as_deref(),
            Some(Expr::BoolLiteral(true))
        ));
    }
}
