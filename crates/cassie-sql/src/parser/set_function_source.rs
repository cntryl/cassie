//! FROM-only UNNEST calls, including implicit lateral scope and ordinality.

use super::super::lexical;
use super::{parse_function, relation_alias, QuerySource, SqlError};

/// `ROWS FROM (function(...) [AS (definitions)]) [WITH ORDINALITY] [alias]`, for
/// one function.
fn parse_rows_from(raw: &str, open: usize) -> Result<QuerySource, SqlError> {
    let close = lexical::matching_paren(raw, open)
        .ok_or_else(|| SqlError::syntax("invalid ROWS FROM list".into()))?;
    let functions = super::split_csv(&raw[open + 1..close]);
    let [function] = functions.as_slice() else {
        return Err(SqlError::unsupported(
            "ROWS FROM with several functions is not supported".into(),
        ));
    };
    let function = lexical::trim_separators(function);
    let outer = lexical::trim_separators(&raw[close + 1..]);
    let end = function
        .find('(')
        .and_then(|open| lexical::matching_paren(function, open))
        .ok_or_else(|| SqlError::syntax("invalid function in ROWS FROM".into()))?;
    let call = &function[..=end];
    let definitions = lexical::trim_separators(&function[end + 1..]);
    if definitions.is_empty() {
        return parse(&format!("{call} {outer}"))?.ok_or_else(|| {
            SqlError::unsupported("this function is not supported in ROWS FROM".into())
        });
    }
    let ordinal_end = lexical::pattern_end(outer, 0, "with ordinality");
    let head = ordinal_end.map_or(outer, |end| lexical::trim_separators(&outer[end..]));
    let function = parse_function(call)?
        .ok_or_else(|| SqlError::syntax("invalid function in ROWS FROM".into()))?;
    super::record_function_source::parse_listed(function, definitions, head, ordinal_end.is_some())
}

fn table_function_name(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_owned()
}

pub(super) fn parse(raw: &str) -> Result<Option<QuerySource>, SqlError> {
    if let Some(open) = lexical::pattern_end(raw, 0, "rows from")
        .map(|end| lexical::separator_end(raw, end))
        .filter(|open| raw[*open..].starts_with('('))
    {
        return parse_rows_from(raw, open).map(Some);
    }
    let Some(open) = raw.find('(') else {
        return Ok(None);
    };
    if !crate::registry::table_sources::is_generated(raw[..open].trim()) {
        return Ok(None);
    }
    let close = lexical::matching_paren(raw, open)
        .ok_or_else(|| SqlError::new("invalid UNNEST table-function call".into()))?;
    if crate::registry::table_sources::is_json_table(raw[..open].trim()) {
        return super::json_table_source::parse(raw, open, close).map(Some);
    }
    let mut function = parse_function(&raw[..=close])?
        .ok_or_else(|| SqlError::new("invalid UNNEST table-function call".into()))?;
    let tail = lexical::trim_separators(&raw[close + 1..]);
    let ordinal_end = lexical::pattern_end(tail, 0, "with ordinality");
    // `_pg_expandarray` returns the elements as `x` and their positions as `n`.
    let is_numbered = function
        .name
        .eq_ignore_ascii_case("information_schema._pg_expandarray");
    if is_numbered && ordinal_end.is_some() {
        return Err(SqlError::unsupported(
            "WITH ORDINALITY is not supported for _pg_expandarray".into(),
        ));
    }
    let with_ordinality = is_numbered || ordinal_end.is_some();
    let tail = ordinal_end.map_or(tail, |end| &tail[end..]);
    if let Some(record) = crate::registry::table_sources::record_source(&function.name) {
        return super::record_function_source::parse(function, record, tail, with_ordinality)
            .map(Some);
    }
    let own_name = table_function_name(&function.name);
    let splits = crate::registry::table_sources::array_splitter(&function.name).is_some();
    if is_numbered {
        "unnest".clone_into(&mut function.name);
    } else {
        crate::registry::table_sources::expand_splitter(&mut function);
    }
    let json = crate::registry::table_sources::json_element_source(&function.name);
    let unnest = crate::registry::table_sources::is_unnest(&function.name);
    let default_name = if let Some(json) = json {
        json.function_name()
    } else if splits || crate::registry::table_sources::is_object_keys(&function.name) {
        own_name
    } else if crate::registry::table_sources::is_json_path_query(&function.name) {
        "value".to_owned()
    } else if crate::registry::table_sources::is_partition_ancestors(&function.name) {
        "pg_partition_ancestors".to_owned()
    } else if unnest {
        "unnest".to_owned()
    } else {
        "generate_series".to_owned()
    };
    let count = match json {
        Some(json) => json.column_count(),
        None if unnest => function.args.len(),
        None => 1,
    };
    let source = QuerySource::TableFunction {
        name: function.name.clone(),
        function,
        lateral: true,
        with_ordinality,
        form: None,
    };
    let aliased = relation_alias::parse(source, tail)?;
    let (source, alias, mut column_aliases, explicit_alias) = match aliased {
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => (source, alias, column_aliases, true),
        source => (Box::new(source), default_name.clone(), Vec::new(), false),
    };
    for index in column_aliases.len()..count + usize::from(with_ordinality) {
        column_aliases.push(if is_numbered {
            if index == 0 { "x" } else { "n" }.to_owned()
        } else if index < count {
            if let Some(json) = json {
                json.column_name(index).to_owned()
            } else if count == 1 && explicit_alias {
                alias.clone()
            } else {
                default_name.clone()
            }
        } else {
            "ordinality".to_owned()
        });
    }
    Ok(Some(QuerySource::Aliased {
        source,
        alias,
        column_aliases,
    }))
}
