use super::SqlError;
use crate::ast::IdentifierPath;
use crate::column_identifier::ColumnIdentifierPath;

pub(in crate::parser) fn parse_relation_path(raw: &str) -> Result<IdentifierPath, SqlError> {
    IdentifierPath::parse(raw).map_err(SqlError::new)
}

/// Reads a relation name and renders it so that reading it again finds the
/// same parts: a quoted part keeps its spelling, spaces and dots.
pub(in crate::parser) fn parse_relation_name(raw: &str) -> Result<String, SqlError> {
    let path = parse_relation_path(raw.trim())?;
    let split_by_a_space = path.components().iter().any(|component| {
        !component.is_delimited() && component.value().chars().any(char::is_whitespace)
    });
    if split_by_a_space {
        return Err(SqlError::new(format!(
            "invalid identifier '{}'",
            raw.trim()
        )));
    }
    Ok(path.into_string())
}

pub(in crate::parser) fn parse_identifier(raw: &str) -> Result<String, SqlError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }

    if let Some(body) = raw.strip_prefix('"') {
        let Some((decoded, consumed)) =
            crate::identifier_text::quoted(body, crate::identifier_text::IDENTIFIER_BYTES)
        else {
            return Err(SqlError::new(format!(
                "unterminated quoted identifier '{raw}'"
            )));
        };
        if decoded.is_empty() {
            return Err(SqlError::new("empty quoted identifier".to_owned()));
        }
        if consumed == body.len() {
            return Ok(decoded);
        }
        return parse_relation_path(raw).map(IdentifierPath::into_string);
    }

    if raw.chars().any(char::is_whitespace) {
        return Err(SqlError::new(format!("invalid identifier '{raw}'")));
    }

    if raw.contains('.') {
        return parse_relation_path(raw).map(IdentifierPath::into_string);
    }
    Ok(crate::identifier_text::prefix(raw).to_ascii_lowercase())
}

pub(in crate::parser) fn parse_column_identifier(raw: &str) -> Result<String, SqlError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let path = ColumnIdentifierPath::parse_sql(raw).map_err(SqlError::new)?;
    if path.is_qualified() {
        return Err(SqlError::new(format!("invalid column identifier '{raw}'")));
    }
    Ok(path.declared_name())
}

pub(in crate::parser) fn parse_column_reference(raw: &str) -> Result<String, SqlError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let path = ColumnIdentifierPath::parse_sql(raw).map_err(SqlError::new)?;
    if path.is_qualified() {
        return Err(SqlError::new(format!("invalid column identifier '{raw}'")));
    }
    Ok(path.field_lookup_key())
}

pub(super) fn parse_column_identifier_list(raw: &str) -> Result<Vec<String>, SqlError> {
    super::split_csv(raw)
        .into_iter()
        .map(|field| parse_column_reference(field.trim()))
        .collect()
}

pub(super) fn parse_column_declaration_list(raw: &str) -> Result<Vec<String>, SqlError> {
    super::split_csv(raw)
        .into_iter()
        .map(|field| parse_column_identifier(field.trim()))
        .collect()
}
