//! `OVER` and `WINDOW` specifications.
use super::{
    split_csv, split_top_level, strip_parentheses, window_frame, window_function, Expr, HashMap,
    OrderExpr, SqlError, WindowFrame, WindowFunctionCall,
};

pub(in crate::parser) fn parse_window_function_with_named_windows(
    raw: &str,
    named_windows: &NamedWindows,
) -> Result<Option<WindowFunctionCall>, SqlError> {
    let Some((function_raw, over_raw)) = split_top_level(raw, " over") else {
        return Ok(None);
    };
    let function = crate::parser::aggregate_call::parse_function_for_window(function_raw.trim())?
        .ok_or_else(|| SqlError::new("window function requires function call".into()))?;
    let function = window_function::prepare(function)?;

    let (partition_by, order_by, frame) =
        if let Some(over_body) = strip_parentheses(over_raw.trim()) {
            parse_window_spec_with_named_windows(over_body, named_windows)?
        } else {
            let (written, rest) = split_window_name(over_raw.trim());
            let name = parse_window_name(written)?;
            if !rest.is_empty() && named_windows.contains_key(&name) {
                // The caller reads `w label` as a name and an output label.
                return Err(SqlError::syntax(format!(
                    "syntax error at or near \"{rest}\""
                )));
            }
            named_windows
                .get(&name)
                .cloned()
                .ok_or_else(|| missing_window(&name))?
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

/// The window name at the start of `raw`, and the text after it.
fn split_window_name(raw: &str) -> (&str, &str) {
    let end = if raw.starts_with('"') {
        crate::parser::lexical::quoted_end(raw, 0)
    } else {
        raw.find(char::is_whitespace)
    };
    let (name, rest) = raw.split_at(end.unwrap_or(raw.len()));
    (name, rest.trim_start())
}

fn missing_window(name: &str) -> SqlError {
    SqlError::diagnostic("42704", format!("window \"{name}\" does not exist"))
}

pub(in crate::parser) type WindowSpec = (Vec<Expr>, Vec<OrderExpr>, Option<WindowFrame>);
pub(in crate::parser) type NamedWindows = HashMap<String, WindowSpec>;

pub(in crate::parser) fn parse_named_windows(raw: &str) -> Result<NamedWindows, SqlError> {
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
    let uncommented = crate::parser::lexical::without_comments(raw);
    let raw = crate::parser::lexical::trim_separators(&uncommented);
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
        .ok_or_else(|| missing_window(&name))?;
    if base.2.is_some() {
        return Err(SqlError::syntax(format!(
            "cannot copy window \"{name}\" because it has a frame clause"
        )));
    }
    let rest = crate::parser::lexical::trim_separators(&raw[first.len()..]);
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
