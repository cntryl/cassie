//! Column and cast type names: SQL-standard `ARRAY` suffixes, composite
//! type names and the legacy aliases the shared parser rejects.

use super::{DataType, SqlError};

pub(in crate::parser) fn parse_data_type(raw: &str) -> Result<DataType, SqlError> {
    let (base_type, is_sql_standard_array) = split_sql_standard_array_suffix(raw)?;
    let raw = base_type.unwrap_or(raw).trim();
    let raw = information_schema_domain(raw).unwrap_or(raw);
    // SQL requires DOUBLE PRECISION and TEXT; preserve the shared parser's
    // legacy aliases for non-SQL callers, including array element names.
    if let Some(alias) = legacy_sql_type_alias(raw) {
        return Err(SqlError::unsupported(format!(
            "unsupported data type '{alias}'"
        )));
    }
    if is_single_byte_char(raw) {
        let single = DataType::Char { length: Some(1) };
        return Ok(if is_sql_standard_array {
            DataType::Array(Box::new(single))
        } else {
            single
        });
    }
    let builtin = quoted_builtin_type(raw).unwrap_or_else(|| raw.to_owned());
    let parsed = DataType::parse_sql(&builtin);
    if parsed.is_err() {
        // `name[]` of a composite type. PostgreSQL does not enforce declared
        // dimensions, so `name[][]` is the same type.
        if let Some(element) = raw.strip_suffix("[]") {
            let mut element = element.trim_end();
            while let Some(inner) = element.strip_suffix("[]") {
                element = inner.trim_end();
            }
            if let Some(composite) = super::super::type_scope::resolve_named_type(element) {
                return Ok(DataType::Array(Box::new(DataType::Composite(composite))));
            }
        }
        if let Some(composite) = super::super::type_scope::resolve_named_type(raw) {
            let composite = DataType::Composite(composite);
            return Ok(if is_sql_standard_array {
                DataType::Array(Box::new(composite))
            } else {
                composite
            });
        }
    }
    let data_type = parsed.map_err(|message| {
        if message.starts_with("NUMERIC precision")
            || message.starts_with("NUMERIC scale")
            || message.starts_with("FLOAT precision")
        {
            SqlError::invalid_parameter_value(message)
        } else if message.starts_with("unsupported data type '") && !is_known_unselected_type(raw) {
            let name = raw.trim();
            SqlError::undefined_object(format!("type \"{name}\" does not exist"))
        } else {
            SqlError::new(message)
        }
    })?;
    Ok(if is_sql_standard_array {
        if matches!(data_type, DataType::Array(_) | DataType::JsonPath) {
            return Err(SqlError::new(if matches!(data_type, DataType::JsonPath) {
                "JSONPATH arrays are not supported".into()
            } else {
                "array-of-array types are not supported".into()
            }));
        }
        DataType::Array(Box::new(data_type))
    } else {
        data_type
    })
}

/// The base type of a domain of `information_schema`, whose views use them for
/// their columns.
fn information_schema_domain(raw: &str) -> Option<&'static str> {
    const PREFIX: &str = "information_schema.";
    let schema = raw.get(..PREFIX.len())?;
    if !schema.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    match raw[PREFIX.len()..].to_ascii_lowercase().as_str() {
        "sql_identifier" => Some("name"),
        "character_data" => Some("varchar"),
        "cardinal_number" => Some("integer"),
        "yes_or_no" => Some("varchar(3)"),
        "time_stamp" => Some("timestamptz(2)"),
        _ => None,
    }
}

/// `"char"` in quotes is a type of one byte, unlike `char`.
fn is_single_byte_char(raw: &str) -> bool {
    let local = match raw.get(..11) {
        Some(schema) if schema.eq_ignore_ascii_case("pg_catalog.") => &raw[11..],
        _ => raw,
    };
    local == "\"char\""
}

fn quoted_builtin_type(raw: &str) -> Option<String> {
    let mut base = raw.trim_end();
    let mut array = false;
    while let Some(element) = base.strip_suffix("[]") {
        array = true;
        base = element.trim_end();
    }
    let path = crate::ast::IdentifierPath::parse(base).ok()?;
    if path
        .components()
        .iter()
        .all(|component| !component.is_delimited())
    {
        return None;
    }
    let components = path.components();
    let local = components.last()?;
    let local_name = if local.is_delimited() {
        local.value().to_owned()
    } else {
        local.value().to_ascii_lowercase()
    };
    if !is_selected_quoted_builtin(&local_name) {
        return None;
    }
    if components.len() == 2 {
        let schema = &components[0];
        let schema_name = schema.value();
        if schema_name != "pg_catalog" {
            return None;
        }
    }
    if components.len() > 2 {
        return None;
    }
    let mut name = if local.is_delimited() {
        local.value().to_owned()
    } else {
        local_name
    };
    if components.len() == 2 {
        name = format!("pg_catalog.{name}");
    }
    if array {
        name.push_str("[]");
    }
    Some(name)
}

fn is_selected_quoted_builtin(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "boolean"
            | "bytea"
            | "date"
            | "float4"
            | "float8"
            | "int2"
            | "int4"
            | "int8"
            | "integer"
            | "json"
            | "jsonb"
            | "name"
            | "numeric"
            | "oid"
            | "regclass"
            | "regproc"
            | "regprocedure"
            | "regtype"
            | "text"
            | "time"
            | "timestamp"
            | "timestamptz"
            | "timetz"
            | "uuid"
            | "varchar"
    )
}

fn split_sql_standard_array_suffix(raw: &str) -> Result<(Option<&str>, bool), SqlError> {
    let Some(suffix_start) = sql_standard_array_suffix_start(raw) else {
        return Ok((None, false));
    };
    let base_type = raw[..suffix_start].trim_end();
    let suffix = raw[suffix_start + " array".len()..].trim();
    if base_type.is_empty() {
        return Err(SqlError::new(
            "array type suffix requires an element type".into(),
        ));
    }
    if suffix.is_empty() {
        return Ok((Some(base_type), true));
    }
    let Some(dimensions) = suffix
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    else {
        return Err(SqlError::new(format!(
            "invalid SQL array type dimensions '{suffix}'"
        )));
    };
    if dimensions.trim().parse::<u32>().is_err() {
        return Err(SqlError::new(format!(
            "invalid SQL array type dimensions '{suffix}'"
        )));
    }
    Ok((Some(base_type), true))
}

fn sql_standard_array_suffix_start(raw: &str) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut in_quoted_identifier = false;
    let mut depth = 0_usize;
    let mut suffix_start = None;
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                if in_quoted_identifier && bytes.get(index + 1) == Some(&b'"') {
                    index += 2;
                    continue;
                }
                in_quoted_identifier = !in_quoted_identifier;
                index += 1;
            }
            b'(' if !in_quoted_identifier => {
                depth += 1;
                index += 1;
            }
            b')' if !in_quoted_identifier => {
                depth = depth.saturating_sub(1);
                index += 1;
            }
            _ if !in_quoted_identifier && depth == 0 && index + 5 <= bytes.len() => {
                let has_keyword_boundary = index > 0
                    && bytes[index - 1].is_ascii_whitespace()
                    && bytes[index..index + 5].eq_ignore_ascii_case(b"array")
                    && bytes
                        .get(index + 5)
                        .is_none_or(|byte| byte.is_ascii_whitespace() || *byte == b'[');
                if has_keyword_boundary {
                    suffix_start = Some(index - 1);
                }
                index += 1;
            }
            _ => index += 1,
        }
    }

    suffix_start
}

fn is_known_unselected_type(raw: &str) -> bool {
    let mut type_name = raw.trim();
    type_name = type_name
        .strip_prefix("pg_catalog.")
        .unwrap_or(type_name)
        .trim_matches('"');
    if let Some((base, _)) = type_name.split_once('(') {
        type_name = base.trim();
    }
    if let Some(base) = type_name.strip_suffix("[]") {
        type_name = base.trim();
    }
    let type_name = type_name.to_ascii_lowercase();
    matches!(
        type_name.as_str(),
        "name"
            | "char"
            | "unknown"
            | "money"
            | "xml"
            | "point"
            | "line"
            | "lseg"
            | "box"
            | "path"
            | "polygon"
            | "circle"
            | "int4range"
            | "int8range"
            | "numrange"
            | "tsrange"
            | "tstzrange"
            | "daterange"
    )
}

fn legacy_sql_type_alias(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    let element_type = raw.strip_suffix("[]").unwrap_or(raw).trim();
    if element_type.eq_ignore_ascii_case("double") {
        Some("double")
    } else if element_type.eq_ignore_ascii_case("string") {
        Some("string")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_data_type, DataType};
    use crate::parser::with_type_scope;
    use cassie_core::types::{CompositeField, CompositeRef, CompositeType};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn should_resolve_scoped_types_only_when_builtin_type_parsing_fails() {
        // Arrange
        let address = CompositeRef::new(CompositeType {
            oid: 16_384,
            array_oid: 16_385,
            qualified_name: "postgres.public.address".to_owned(),
            name: "address".to_owned(),
            revision: 1,
            fields: vec![CompositeField {
                name: "line".to_owned(),
                data_type: DataType::Text,
            }],
            dropped_positions: Vec::new(),
        });
        let lookups = Rc::new(RefCell::new(Vec::new()));
        let resolver = {
            let lookups = Rc::clone(&lookups);
            let address = address.clone();
            Rc::new(move |raw: &str| {
                lookups.borrow_mut().push(raw.to_owned());
                matches!(raw, "address" | "BIGINT").then(|| address.clone())
            })
        };

        // Act
        let [integer, bracket_array, standard_array, custom, custom_brackets, custom_standard, missing] =
            with_type_scope(resolver, || {
                [
                    "BIGINT",
                    "BIGINT[]",
                    "TEXT ARRAY",
                    "address",
                    "address[][]",
                    "address ARRAY",
                    "unregistered_type",
                ]
                .map(parse_data_type)
            });

        // Assert
        assert_eq!(integer.unwrap(), DataType::BigInt);
        assert_eq!(
            bracket_array.unwrap(),
            DataType::Array(Box::new(DataType::BigInt))
        );
        assert_eq!(
            standard_array.unwrap(),
            DataType::Array(Box::new(DataType::Text))
        );
        let address = DataType::Composite(address);
        assert_eq!(custom.unwrap(), address);
        let address_array = DataType::Array(Box::new(address));
        assert_eq!(custom_brackets.unwrap(), address_array);
        assert_eq!(custom_standard.unwrap(), address_array);
        assert!(missing.is_err());
        assert_eq!(
            *lookups.borrow(),
            ["address", "address", "address", "unregistered_type"],
        );
    }
}
