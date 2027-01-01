use super::super::expr::{parse_expression, split_csv};
use super::schema_identifiers::{parse_column_reference, parse_identifier, parse_relation_path};
use super::{
    find_matching_paren, find_top_level_keyword, AlterIndexOperation, AlterIndexStatement,
    CreateIndexStatement, DropIndexStatement, Expr, IndexKind, ParsedStatement, QueryStatement,
    SqlError,
};
use crate::ast::{DropIndexTarget, IdentifierPath};

use super::{parse_if_exists, parse_if_not_exists, starts_with_keyword};

type ParsedIndexFields<'a> = (
    Vec<String>,
    Vec<Expr>,
    std::collections::BTreeMap<String, String>,
    &'a str,
);
type ParsedIndexKeyModifiers<'a> = (&'a str, Option<String>, Option<String>, Option<String>);

pub(in crate::parser) fn parse_create_index_statement(
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let lower = trimmed.to_lowercase();

    let mut unique = false;
    let remainder = if lower.starts_with("create unique index ") {
        unique = true;
        &trimmed["create unique index ".len()..]
    } else if lower.starts_with("create index ") {
        &trimmed["create index ".len()..]
    } else {
        return Err(SqlError::new(
            "unsupported CREATE INDEX statement".to_string(),
        ));
    };

    if starts_with_keyword(remainder, "concurrently") {
        return Err(SqlError::new(
            "CREATE INDEX CONCURRENTLY is not supported in this version".to_string(),
        ));
    }

    let (if_not_exists, remainder) = parse_if_not_exists(remainder);

    let on_pos = find_top_level_keyword(remainder, 0, "on")
        .ok_or_else(|| SqlError::new("CREATE INDEX requires 'ON' clause".to_string()))?;

    let name = parse_create_index_name(remainder[..on_pos].trim())?;

    let remainder = remainder[on_pos + 2..].trim();
    let (table, remainder) = parse_index_target(remainder)?;
    let (kind, access_method, remainder) = parse_index_kind(remainder)?;
    let (fields, expressions, key_options, remainder) = parse_index_fields(remainder)?;
    let (include_fields, remainder) = parse_index_include_fields(remainder)?;
    let (leading_nulls_policy, remainder) = parse_index_nulls_policy(remainder)?;
    let (mut options, remainder) = parse_index_options(remainder)?;
    let (trailing_nulls_policy, remainder) = parse_index_nulls_policy(remainder)?;
    let (predicate, remainder) = parse_index_predicate(remainder)?;
    if leading_nulls_policy.is_some() && trailing_nulls_policy.is_some() {
        return Err(SqlError::new(
            "CREATE INDEX has more than one NULLS DISTINCT policy".to_string(),
        ));
    }
    reject_reserved_index_options(&options)?;
    options.extend(key_options);
    let nulls_policy = leading_nulls_policy.or(trailing_nulls_policy);
    if nulls_policy.is_some() && (!unique || kind != IndexKind::Scalar) {
        return Err(SqlError::unsupported(
            "NULLS [NOT] DISTINCT is supported only for unique scalar indexes".to_string(),
        ));
    }
    let nulls_not_distinct = nulls_policy.unwrap_or(false);
    if nulls_not_distinct {
        options.insert(
            crate::index_options::NULLS_NOT_DISTINCT_OPTION.to_string(),
            "true".to_string(),
        );
    }

    if !remainder.is_empty() {
        return Err(SqlError::new("unsupported CREATE INDEX syntax".to_string()));
    }

    validate_index_method_keys(kind, &fields, &expressions)?;
    insert_access_method_option(&mut options, kind, access_method);

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::CreateIndex(CreateIndexStatement {
            name,
            table: table.clone(),
            fields,
            expressions,
            include_fields,
            predicate,
            if_not_exists,
            unique,
            kind,
            options,
        }),
    })
}

fn parse_index_nulls_policy(raw: &str) -> Result<(Option<bool>, &str), SqlError> {
    let raw = raw.trim_start();
    if !starts_with_keyword(raw, "nulls") {
        return Ok((None, raw));
    }
    let rest = raw["nulls".len()..].trim_start();
    if starts_with_keyword(rest, "not") {
        let distinct = rest["not".len()..].trim_start();
        if !starts_with_keyword(distinct, "distinct") {
            return Err(SqlError::new("NULLS NOT requires DISTINCT".to_string()));
        }
        return Ok((Some(true), distinct["distinct".len()..].trim_start()));
    }
    if starts_with_keyword(rest, "distinct") {
        return Ok((Some(false), rest["distinct".len()..].trim_start()));
    }
    Err(SqlError::new(
        "NULLS requires DISTINCT or NOT DISTINCT".to_string(),
    ))
}

pub(in crate::parser) fn parse_drop_index_statement(
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed[10..].trim();

    let (if_exists, rest) = parse_if_exists(rest);
    if starts_with_keyword(rest, "concurrently") {
        return Err(SqlError::new(
            "DROP INDEX CONCURRENTLY is not supported".to_string(),
        ));
    }
    let (name, table) = match find_top_level_keyword(rest, 0, "on") {
        Some(on_pos) => {
            let name = rest[..on_pos].trim();
            let table = rest[on_pos + 2..].trim();
            if name.is_empty() || table.is_empty() {
                return Err(SqlError::new(
                    "DROP INDEX requires index name and table".to_string(),
                ));
            }
            if table.contains(' ') {
                return Err(SqlError::new(
                    "unsupported tokens after DROP INDEX table name".to_string(),
                ));
            }
            (name, table.to_string())
        }
        None if !rest.is_empty() => (rest, String::new()),
        None => {
            return Err(SqlError::new(
                "unsupported tokens after DROP INDEX name".to_string(),
            ));
        }
    };

    let name = ["cascade", "restrict"]
        .into_iter()
        .find_map(|behavior| super::strip_keyword_suffix(name, behavior))
        .unwrap_or(name);
    let mut names = super::super::expr::split_csv(name)
        .into_iter()
        .map(super::schema_identifiers::parse_relation_name)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    let name = names
        .next()
        .ok_or_else(|| SqlError::syntax("DROP INDEX requires an index name".into()))?;
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropIndex(DropIndexStatement {
            name,
            additional: names
                .map(|name| DropIndexTarget {
                    name,
                    table: table.clone(),
                })
                .collect(),
            table,
            if_exists,
        }),
    })
}

pub(in crate::parser) fn parse_alter_index_statement(
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let prefix = super::super::lexical::pattern_end(trimmed, 0, "alter index")
        .ok_or_else(|| SqlError::syntax("expected ALTER INDEX".into()))?;
    let alteration = trimmed[prefix..].trim();
    let (if_exists, alteration) = parse_if_exists(alteration);
    if let Some(rename) = parse_index_rename(trimmed, alteration, if_exists)? {
        return Ok(rename);
    }
    let set_position = find_top_level_keyword(alteration, 0, "set");
    let reset_position = find_top_level_keyword(alteration, 0, "reset");
    let (position, action) = match (set_position, reset_position) {
        (Some(set), Some(reset)) if set < reset => (set, "set"),
        (Some(set), None) => (set, "set"),
        (_, Some(reset)) => (reset, "reset"),
        (None, None) => {
            return Err(SqlError::new(
                "ALTER INDEX requires SET or RESET storage parameters".to_string(),
            ));
        }
    };
    let name = alteration[..position].trim();
    if name.is_empty() {
        return Err(SqlError::new(
            "ALTER INDEX requires an index name".to_string(),
        ));
    }
    crate::ast::IdentifierPath::parse(name).map_err(SqlError::new)?;

    let values = alteration[position + action.len()..].trim();
    let body_start = values.find('(').ok_or_else(|| {
        SqlError::new("ALTER INDEX storage parameters require parentheses".to_string())
    })?;
    let close = find_matching_paren(values, body_start).ok_or_else(|| {
        SqlError::new("ALTER INDEX storage parameters require closing ')'".to_string())
    })?;
    if !values[close + 1..].trim().is_empty() {
        return Err(SqlError::new(
            "unsupported tokens after ALTER INDEX parameters".to_string(),
        ));
    }
    let body = &values[body_start + 1..close];
    let operation = if action == "set" {
        let options = parse_index_option_assignments(body)?;
        if options.is_empty() {
            return Err(SqlError::new(
                "ALTER INDEX SET requires at least one parameter".to_string(),
            ));
        }
        reject_reserved_index_options(&options)?;
        AlterIndexOperation::Set(options)
    } else {
        let options = split_csv(body)
            .into_iter()
            .map(|option| {
                let option = option.trim();
                if option.is_empty() || option.contains('=') {
                    return Err(SqlError::new(
                        "ALTER INDEX RESET requires parameter names".to_string(),
                    ));
                }
                let name = parse_identifier(option)?;
                Ok(name.to_ascii_lowercase())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if options.is_empty() {
            return Err(SqlError::new(
                "ALTER INDEX RESET requires at least one parameter".to_string(),
            ));
        }
        AlterIndexOperation::Reset(options)
    };

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::AlterIndex(AlterIndexStatement {
            name: name.to_string(),
            collection: String::new(),
            if_exists,
            operation,
        }),
    })
}

fn parse_index_rename(
    trimmed: &str,
    alteration: &str,
    if_exists: bool,
) -> Result<Option<ParsedStatement>, SqlError> {
    if let Some((position, end)) =
        super::super::lexical::find_top_level_span(alteration, 0, "rename to")
    {
        let name = super::super::materialized_view::parse_relation_identifier(
            alteration[..position].trim(),
        )?;
        let new_name =
            super::super::materialized_view::parse_relation_identifier(alteration[end..].trim())?;
        if new_name.components().len() != 1 {
            return Err(SqlError::syntax(
                "RENAME TO requires an unqualified new name".into(),
            ));
        }
        return Ok(Some(ParsedStatement {
            raw_sql: trimmed.to_string(),
            statement: QueryStatement::AlterIndex(AlterIndexStatement {
                name: name.into_string(),
                collection: String::new(),
                if_exists,
                operation: AlterIndexOperation::Rename {
                    new_name: new_name.into_string(),
                },
            }),
        }));
    }
    Ok(None)
}

pub(in crate::parser) fn parse_index_target(
    raw: &str,
) -> Result<(crate::ast::IdentifierPath, &str), SqlError> {
    let raw = raw.trim_start();
    if raw.is_empty() {
        return Err(SqlError::new(
            "missing table name in CREATE INDEX".to_string(),
        ));
    }

    let mut in_quotes = false;
    let split = raw
        .char_indices()
        .find_map(|(idx, ch)| {
            in_quotes ^= ch == '"';
            (!in_quotes && (ch.is_whitespace() || ch == '(')).then_some(idx)
        })
        .unwrap_or(raw.len());
    let table = parse_relation_path(&raw[..split])?;
    Ok((table, raw[split..].trim_start()))
}

pub(in crate::parser) fn parse_index_kind(
    raw: &str,
) -> Result<(IndexKind, Option<&'static str>, &str), SqlError> {
    if !starts_with_keyword(raw, "using") {
        return Ok((IndexKind::Scalar, None, raw));
    }

    let remainder = raw[5..].trim_start();
    if starts_with_keyword(remainder, "btree") {
        return Ok((
            IndexKind::Scalar,
            Some("btree"),
            remainder[5..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "hash") {
        return Ok((IndexKind::Scalar, Some("hash"), remainder[4..].trim_start()));
    }
    if starts_with_keyword(remainder, "gin") {
        return Err(SqlError::unsupported(
            "SQL GIN indexes are unsupported; use USING fulltext for Cassie full-text indexes"
                .into(),
        ));
    }
    if starts_with_keyword(remainder, "fulltext") {
        return Ok((
            IndexKind::FullText,
            Some("fulltext"),
            remainder[8..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "vector") {
        return Ok((
            IndexKind::Vector,
            Some("vector"),
            remainder[6..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "hnsw") {
        return Ok((IndexKind::Vector, Some("hnsw"), remainder[4..].trim_start()));
    }
    if starts_with_keyword(remainder, "ivfflat") {
        return Ok((
            IndexKind::Vector,
            Some("ivfflat"),
            remainder[7..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "column") {
        return Ok((
            IndexKind::Column,
            Some("column"),
            remainder[6..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "time_series") {
        return Ok((
            IndexKind::TimeSeries,
            Some("time_series"),
            remainder[11..].trim_start(),
        ));
    }
    if starts_with_keyword(remainder, "timeseries") {
        return Ok((
            IndexKind::TimeSeries,
            Some("timeseries"),
            remainder[10..].trim_start(),
        ));
    }

    Err(SqlError::new("unsupported index method".to_string()))
}

pub(in crate::parser) fn parse_index_fields(raw: &str) -> Result<ParsedIndexFields<'_>, SqlError> {
    let raw = raw.trim();
    if !raw.starts_with('(') {
        return Err(SqlError::new(
            "CREATE INDEX requires indexed field list in parentheses".to_string(),
        ));
    }

    let close = find_matching_paren(raw, 0)
        .ok_or_else(|| SqlError::new("CREATE INDEX field list missing closing ')'".to_string()))?;
    let field_spec = &raw[1..close];
    if field_spec.trim().is_empty() {
        return Err(SqlError::new(
            "CREATE INDEX field cannot be empty".to_string(),
        ));
    }

    let before = raw[close + 1..].trim();
    let mut fields = Vec::new();
    let mut expressions = Vec::new();
    let mut key_options = std::collections::BTreeMap::new();
    let mut has_key_modifiers = false;
    for (position, field) in split_csv(field_spec).into_iter().enumerate() {
        let field = field.trim();
        if field.is_empty() {
            return Err(SqlError::new(
                "CREATE INDEX field cannot be empty".to_string(),
            ));
        }
        let (field, operator_class, order, nulls) = parse_index_key_modifiers(field)?;
        for (option, value) in [
            ("operator_class", operator_class),
            ("order", order),
            ("nulls", nulls),
        ] {
            if let Some(value) = value {
                has_key_modifiers = true;
                key_options.insert(
                    crate::index_options::key_option_name(position, option),
                    value,
                );
            }
        }
        if is_index_field_identifier(field) || (field.starts_with('"') && !is_quoted_call(field)) {
            fields.push(parse_column_reference(field)?);
        } else {
            if field.contains(';') {
                return Err(SqlError::new(
                    "invalid expression index definition".to_string(),
                ));
            }
            expressions.push(parse_expression(field)?);
        }
    }

    if has_key_modifiers && !fields.is_empty() && !expressions.is_empty() {
        return Err(SqlError::unsupported(
            "ordered or operator-class index keys cannot mix field and expression keys".to_string(),
        ));
    }

    Ok((fields, expressions, key_options, before))
}

fn parse_index_key_modifiers(raw: &str) -> Result<ParsedIndexKeyModifiers<'_>, SqlError> {
    let mut field = raw.trim_end();
    let mut order = None;
    let mut nulls = None;
    if let Some(remainder) = strip_trailing_words(field, &["nulls", "first"]) {
        field = remainder;
        nulls = Some("first".to_string());
    } else if let Some(remainder) = strip_trailing_words(field, &["nulls", "last"]) {
        field = remainder;
        nulls = Some("last".to_string());
    }
    if let Some(remainder) = strip_trailing_words(field, &["asc"]) {
        field = remainder;
        order = Some("asc".to_string());
    } else if let Some(remainder) = strip_trailing_words(field, &["desc"]) {
        field = remainder;
        order = Some("desc".to_string());
    }

    let mut operator_class = None;
    if let Some((remainder, candidate)) = strip_trailing_operator_class(field) {
        field = remainder;
        operator_class = Some(catalog_pattern_class(&candidate).map_or(candidate, str::to_owned));
    }
    if field.trim().is_empty() {
        return Err(SqlError::new(
            "CREATE INDEX key modifier requires an indexed field".to_string(),
        ));
    }
    Ok((field.trim_end(), operator_class, order, nulls))
}

fn strip_trailing_words<'a>(raw: &'a str, words: &[&str]) -> Option<&'a str> {
    let mut end = raw.trim_end().len();
    for expected in words.iter().rev() {
        let candidate = &raw[..end];
        let split = candidate.rfind(char::is_whitespace);
        let (prefix, last) = split.map_or(("", candidate), |split| {
            (&candidate[..split], &candidate[split + 1..])
        });
        if !last.eq_ignore_ascii_case(expected) {
            return None;
        }
        end = prefix.trim_end().len();
    }
    Some(&raw[..end])
}

/// The local name of a pattern operator class that `candidate` qualifies.
fn catalog_pattern_class(candidate: &str) -> Option<&'static str> {
    let local = candidate
        .get(..11)
        .filter(|schema| schema.eq_ignore_ascii_case("pg_catalog."))
        .and_then(|_| candidate.get(11..))?;
    [
        "text_pattern_ops",
        "varchar_pattern_ops",
        "bpchar_pattern_ops",
    ]
    .into_iter()
    .find(|class| local.eq_ignore_ascii_case(class))
}

fn strip_trailing_operator_class(raw: &str) -> Option<(&str, String)> {
    let trimmed = raw.trim_end();
    let split = trimmed.rfind(char::is_whitespace)?;
    let candidate = trimmed[split + 1..].trim();
    if candidate.is_empty() {
        return None;
    }
    if let Some(class) = catalog_pattern_class(candidate) {
        let remainder = trimmed[..split].trim_end();
        return (!remainder.is_empty()).then(|| (remainder, class.to_string()));
    }
    let path = IdentifierPath::parse(candidate).ok()?;
    if !path
        .components()
        .last()?
        .value()
        .to_ascii_lowercase()
        .ends_with("_ops")
    {
        return None;
    }
    let candidate = path
        .components()
        .iter()
        .map(|component| {
            if component.is_delimited() {
                format!("\"{}\"", component.value().replace('"', "\"\""))
            } else {
                component.value().to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    let remainder = trimmed[..split].trim_end();
    (!remainder.is_empty()).then_some((remainder, candidate))
}

/// Whether a key that starts with a quoted name is a call, as in `"lower"(name)`.
fn is_quoted_call(raw: &str) -> bool {
    crate::parser::clauses::find_top_level_keyword_span(raw, 0, "(").is_some()
}

pub(in crate::parser) fn is_index_field_identifier(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

pub(in crate::parser) fn parse_index_include_fields(
    raw: &str,
) -> Result<(Vec<String>, &str), SqlError> {
    let raw = raw.trim();
    if raw.is_empty() || !starts_with_keyword(raw, "include") {
        return Ok((Vec::new(), raw));
    }

    let body = raw["include".len()..].trim_start();
    if !body.starts_with('(') {
        return Err(SqlError::new(
            "INCLUDE requires field list in parentheses".to_string(),
        ));
    }
    let close = body
        .find(')')
        .ok_or_else(|| SqlError::new("INCLUDE field list missing closing ')'".to_string()))?;
    let field_spec = &body[1..close];
    if field_spec.trim().is_empty() {
        return Err(SqlError::new("INCLUDE field cannot be empty".to_string()));
    }

    let mut fields = Vec::new();
    for field in split_csv(field_spec) {
        let field = field.trim();
        if field.is_empty() {
            return Err(SqlError::new("INCLUDE field cannot be empty".to_string()));
        }
        if field
            .chars()
            .any(|character| character.is_whitespace() || matches!(character, '(' | ')' | ';'))
        {
            return Err(SqlError::new(
                "expression INCLUDE definitions are not supported".to_string(),
            ));
        }
        fields.push(field.to_string());
    }

    Ok((fields, body[close + 1..].trim_start()))
}

pub(in crate::parser) fn parse_index_predicate(
    raw: &str,
) -> Result<(Option<Expr>, &str), SqlError> {
    let raw = raw.trim();
    if raw.is_empty() || !starts_with_keyword(raw, "where") {
        return Ok((None, raw));
    }
    let predicate = raw["where".len()..].trim();
    if predicate.is_empty() {
        return Err(SqlError::new(
            "CREATE INDEX WHERE requires predicate".to_string(),
        ));
    }
    Ok((Some(parse_expression(predicate)?), ""))
}

pub(in crate::parser) fn parse_index_options(
    raw: &str,
) -> Result<(std::collections::BTreeMap<String, String>, &str), SqlError> {
    let options = std::collections::BTreeMap::new();
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok((options, raw));
    }

    if !starts_with_keyword(raw, "with") {
        return Ok((options, raw));
    }

    let with_body = raw[4..].trim_start();
    if !with_body.starts_with('(') {
        return Err(SqlError::new(
            "WITH options must be enclosed in parentheses".to_string(),
        ));
    }
    let close = find_matching_paren(with_body, 0)
        .ok_or_else(|| SqlError::new("WITH options must be enclosed in parentheses".to_string()))?;
    let body = &with_body[1..close];
    let options = parse_index_option_assignments(body)?;
    Ok((options, with_body[close + 1..].trim_start()))
}

pub(in crate::parser) fn parse_index_option_assignments(
    body: &str,
) -> Result<std::collections::BTreeMap<String, String>, SqlError> {
    let mut options = std::collections::BTreeMap::new();
    for token in split_csv(body) {
        let token = token.trim();
        let (key, value) = token
            .split_once('=')
            .ok_or_else(|| SqlError::new("index option must be key=value".to_string()))?;
        let key = key.trim().to_lowercase();
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        if key.is_empty() {
            return Err(SqlError::new(
                "index option key cannot be empty".to_string(),
            ));
        }
        options.insert(key, value);
    }
    Ok(options)
}

fn reject_reserved_index_options(
    options: &std::collections::BTreeMap<String, String>,
) -> Result<(), SqlError> {
    if options.keys().any(|key| key.starts_with("__cassie_")) {
        return Err(SqlError::unsupported(
            "index metadata options are reserved for SQL index clauses".to_string(),
        ));
    }
    Ok(())
}

pub(in crate::parser) fn parse_reindex_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let mut remainder = trimmed["reindex".len()..].trim();

    if remainder.starts_with('(') {
        let close = find_matching_paren(remainder, 0)
            .ok_or_else(|| SqlError::syntax("unterminated REINDEX options".to_string()))?;
        let options = &remainder[1..close];
        for option in split_csv(options) {
            let mut parts = option.split_whitespace();
            let name = parts.next().unwrap_or_default();
            let value = parts.next().unwrap_or_default();
            if parts.next().is_some() || value.is_empty() {
                return Err(SqlError::syntax(format!(
                    "invalid REINDEX option '{option}'"
                )));
            }
            match (
                name.to_ascii_lowercase().as_str(),
                value.to_ascii_lowercase().as_str(),
            ) {
                ("verbose" | "concurrently", "false") => {}
                ("concurrently", "true") => {
                    return Err(SqlError::unsupported(
                        "REINDEX CONCURRENTLY is not supported".to_string(),
                    ));
                }
                ("verbose", "true") => {
                    return Err(SqlError::unsupported(
                        "verbose REINDEX output is not supported".to_string(),
                    ));
                }
                _ => {
                    return Err(SqlError::unsupported(format!(
                        "unsupported REINDEX option '{option}'"
                    )));
                }
            }
        }
        remainder = remainder[close + 1..].trim();
    }

    let (object, raw_name) = if starts_with_keyword(remainder, "index") {
        ("index", remainder["index".len()..].trim())
    } else if starts_with_keyword(remainder, "table") {
        ("table", remainder["table".len()..].trim())
    } else {
        return Err(SqlError::unsupported(
            "REINDEX currently supports INDEX and TABLE targets".to_string(),
        ));
    };

    if starts_with_keyword(raw_name, "concurrently") {
        return Err(SqlError::unsupported(
            "REINDEX CONCURRENTLY is not supported".to_string(),
        ));
    }
    if raw_name.is_empty() {
        return Err(SqlError::syntax(format!(
            "REINDEX {object} requires a name"
        )));
    }

    let name = super::schema_identifiers::parse_relation_name(raw_name)?;
    let target = if object == "index" {
        crate::ast::ReindexTarget::Index {
            collection: String::new(),
            name,
        }
    } else {
        crate::ast::ReindexTarget::Table { name }
    };

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::Reindex(crate::ast::ReindexStatement { target }),
    })
}

fn parse_create_index_name(raw_name: &str) -> Result<String, SqlError> {
    if raw_name.is_empty() {
        return Ok(String::new());
    }
    let parsed = parse_identifier(raw_name)?;
    let name = if raw_name.starts_with('"')
        && crate::ast::IdentifierPath::parse(raw_name)
            .map_err(SqlError::new)?
            .components()
            .len()
            == 1
    {
        cassie_core::catalog::scope::canonical_identifier_component(&parsed)
    } else {
        parsed
    };
    if name.is_empty() {
        return Err(SqlError::new("CREATE INDEX missing index name".to_string()));
    }
    Ok(name)
}

fn validate_index_method_keys(
    kind: IndexKind,
    fields: &[String],
    expressions: &[Expr],
) -> Result<(), SqlError> {
    if !matches!(kind, IndexKind::Scalar | IndexKind::Column)
        && fields.len() + expressions.len() > 1
    {
        return Err(SqlError::unsupported(
            "composite indexes are only supported for scalar index methods".to_string(),
        ));
    }
    if !matches!(kind, IndexKind::Scalar) && !expressions.is_empty() {
        return Err(SqlError::unsupported(
            "expression indexes are only supported for scalar index methods".to_string(),
        ));
    }
    Ok(())
}

fn insert_access_method_option(
    options: &mut std::collections::BTreeMap<String, String>,
    kind: IndexKind,
    access_method: Option<&str>,
) {
    let ((IndexKind::Scalar, Some(selected @ "hash"))
    | (IndexKind::Vector, Some(selected @ ("hnsw" | "ivfflat")))) = (kind, access_method)
    else {
        return;
    };
    options.insert(
        crate::index_options::ACCESS_METHOD_OPTION.to_string(),
        selected.to_string(),
    );
}
