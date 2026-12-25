use serde_json::Value as JsonValue;

/// Canonicalizes one BYTEA array element with the storage codec the caller supplies.
pub type ByteaCanonicalizer = fn(&str) -> Result<String, String>;

/// Hook for fixtures whose elements never reach a BYTEA element.
///
/// # Errors
/// Always returns the fixture-only unexpected-element diagnostic.
#[cfg(test)]
pub fn no_bytea(_text: &str) -> Result<String, String> {
    Err("unexpected BYTEA element in array fixture".into())
}

use cassie_core::types::DataType;

pub(crate) mod elements;

/// Parses a JSON array document for the array-text compatibility path.
///
/// # Errors
/// Returns a string diagnostic when the JSON document is invalid.
pub fn parse_json_document(input: &str) -> Result<JsonValue, String> {
    elements::parse_json_document(input)
}

/// Distinguishes malformed input from a selected unsupported element origin.
#[derive(Debug)]
#[doc(hidden)]
pub enum TextArrayError {
    Invalid(String),
    TypeInput(cassie_core::types::extended::TypeInputError),
    UnsupportedJsonDocumentNull,
}

#[doc(hidden)]
pub struct ParsedTextArray {
    pub value: JsonValue,
    pub flat_values: JsonValue,
    pub flat_elements: Vec<ParsedTextArrayElement>,
    pub dimensions: Vec<cassie_core::types::ArrayDimension>,
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum ParsedTextArrayElement {
    SqlNull,
    Value(JsonValue),
}

impl std::fmt::Display for TextArrayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::TypeInput(error) => std::fmt::Display::fmt(error, formatter),
            Self::UnsupportedJsonDocumentNull => formatter
                .write_str("JSON document-null scalar elements in SQL arrays are not supported"),
        }
    }
}

#[doc(hidden)]
pub fn parse_text_array(
    input: &str,
    element_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<JsonValue, TextArrayError> {
    let parsed = parse_text_array_with_dimensions(input, element_type, canonical_bytea)?;
    if !input.trim_start().starts_with('[')
        && matches!(element_type, DataType::Json | DataType::Jsonb)
        && parsed.flat_elements.iter().any(
            |element| matches!(element, ParsedTextArrayElement::Value(value) if value.is_null()),
        )
    {
        return Err(TextArrayError::UnsupportedJsonDocumentNull);
    }
    Ok(parsed.value)
}

#[doc(hidden)]
pub fn parse_sql_text_array(
    input: &str,
    element_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<ParsedTextArray, TextArrayError> {
    let input = input.trim_matches(cassie_core::types::array_value::is_array_space);
    let (dimensions, _) = parse_dimension_prefix(input)?;
    if !input.starts_with('{') && dimensions.is_empty() {
        return Err(TextArrayError::Invalid(
            "malformed array literal: array value must start with '{' or dimensions".to_string(),
        ));
    }
    parse_text_array_with_dimensions(input, element_type, canonical_bytea)
}

#[doc(hidden)]
pub fn parse_text_array_with_dimensions(
    input: &str,
    element_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<ParsedTextArray, TextArrayError> {
    let mut element_type = element_type;
    while let DataType::Array(inner) = element_type {
        element_type = inner;
    }
    let input = input.trim_matches(cassie_core::types::array_value::is_array_space);
    let (explicit_dimensions, body) = parse_dimension_prefix(input)?;
    if explicit_dimensions.is_empty() && input.starts_with('[') {
        return parse_json_text_array(input, element_type, canonical_bytea);
    }

    let parsed = PostgresArrayParser::new(body)
        .parse()
        .map_err(TextArrayError::Invalid)?;
    let mut values = Vec::with_capacity(parsed.elements.len());
    let parsed_dimensions = parsed.dimensions;
    let mut flat_elements = Vec::with_capacity(parsed.elements.len());
    for element in parsed.elements {
        let value = match element {
            ArrayElement::Null => {
                flat_elements.push(ParsedTextArrayElement::SqlNull);
                JsonValue::Null
            }
            ArrayElement::Value(value) => {
                let parsed = if let Some(parsed) = elements::character_input(&value, element_type) {
                    JsonValue::String(parsed.map_err(TextArrayError::TypeInput)?)
                } else {
                    parse_numeric_element(&value, element_type).unwrap_or_else(|| {
                        parse_element(value, element_type, canonical_bytea)
                            .map_err(TextArrayError::Invalid)
                    })?
                };
                flat_elements.push(ParsedTextArrayElement::Value(parsed.clone()));
                parsed
            }
        };
        values.push(value);
    }
    let flat_values = JsonValue::Array(values.clone());
    let value = nest_array_values(values, &parsed_dimensions);
    let dimensions = if explicit_dimensions.is_empty() {
        parsed_dimensions
    } else {
        let declared_elements = explicit_dimensions.iter().try_fold(1usize, |total, item| {
            usize::try_from(item.length)
                .ok()
                .and_then(|length| total.checked_mul(length))
                .ok_or_else(|| TextArrayError::Invalid("array dimension exceeds size limit".into()))
        })?;
        let shape_matches = parsed_dimensions.is_empty()
            || (parsed_dimensions.len() == explicit_dimensions.len()
                && parsed_dimensions
                    .iter()
                    .zip(&explicit_dimensions)
                    .all(|(actual, declared)| actual.length == declared.length));
        if flat_elements.len() != declared_elements || !shape_matches {
            return Err(TextArrayError::Invalid(format!(
                "malformed array literal: \"{input}\""
            )));
        }
        explicit_dimensions
    };
    Ok(ParsedTextArray {
        value,
        flat_values,
        flat_elements,
        dimensions,
    })
}

fn parse_json_text_array(
    input: &str,
    element_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<ParsedTextArray, TextArrayError> {
    if matches!(
        element_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
    ) {
        let value = elements::parse_json_numeric_array(input, element_type, canonical_bytea)
            .map_err(TextArrayError::Invalid)?;
        return parsed_json_array(value);
    }
    let value: JsonValue = if matches!(element_type, DataType::Json | DataType::Jsonb) {
        elements::parse_json_document(input).map_err(TextArrayError::Invalid)?
    } else {
        serde_json::from_str(input)
            .map_err(|error| TextArrayError::Invalid(format!("invalid JSON array: {error}")))?
    };
    let JsonValue::Array(values) = value else {
        return Err(TextArrayError::Invalid(
            "array value must be a JSON array".to_string(),
        ));
    };
    let value = values
        .into_iter()
        .map(|value| {
            if let JsonValue::String(text) = &value {
                if let Some(result) = elements::character_input(text, element_type) {
                    return result
                        .map(JsonValue::String)
                        .map_err(TextArrayError::TypeInput);
                }
            }
            elements::normalize_element(value, element_type, canonical_bytea)
                .map_err(TextArrayError::Invalid)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(JsonValue::Array)?;
    parsed_json_array(value)
}

fn parsed_json_array(value: JsonValue) -> Result<ParsedTextArray, TextArrayError> {
    let length = value.as_array().map_or(0, Vec::len);
    let dimensions = if length == 0 {
        Vec::new()
    } else {
        vec![dimension(length, 1).map_err(TextArrayError::Invalid)?]
    };
    let flat_elements = value
        .as_array()
        .expect("JSON array input was normalized")
        .iter()
        .cloned()
        .map(ParsedTextArrayElement::Value)
        .collect();
    Ok(ParsedTextArray {
        flat_values: value.clone(),
        flat_elements,
        value,
        dimensions,
    })
}

impl ParsedTextArray {
    /// Converts parsed text-array elements to a typed SQL array.
    ///
    /// # Errors
    /// Returns a string diagnostic for invalid or incompatible element values.
    pub fn into_sql_array(
        self,
        element_type: &DataType,
    ) -> Result<cassie_core::types::SqlArray, String> {
        let mut element_type = element_type;
        while let DataType::Array(inner) = element_type {
            element_type = inner;
        }
        let json_elements = matches!(element_type, DataType::Json | DataType::Jsonb);
        let source = if json_elements {
            &self.flat_values
        } else {
            &self.value
        };
        let base = if json_elements {
            cassie_core::types::SqlArray::from_nested_json(source, true)?
        } else {
            cassie_core::types::SqlArray::from_nested_json_typed(source, element_type)?
        };
        let mut elements = base.elements().to_vec();
        for (element, parsed) in elements.iter_mut().zip(self.flat_elements) {
            match parsed {
                ParsedTextArrayElement::SqlNull => *element = cassie_core::types::Value::Null,
                ParsedTextArrayElement::Value(value) if json_elements => {
                    *element = cassie_core::types::Value::Json(value);
                }
                ParsedTextArrayElement::Value(_) => {}
            }
        }
        cassie_core::types::SqlArray::new(self.dimensions, elements)
    }
}

fn dimension(
    length: usize,
    lower_bound: i32,
) -> Result<cassie_core::types::ArrayDimension, String> {
    let length = i32::try_from(length).map_err(|_| "array dimension exceeds INT4".to_string())?;
    Ok(cassie_core::types::ArrayDimension {
        length,
        lower_bound,
    })
}

fn nest_array_values(
    values: Vec<JsonValue>,
    dimensions: &[cassie_core::types::ArrayDimension],
) -> JsonValue {
    let lengths = dimensions
        .iter()
        .map(|dimension| {
            usize::try_from(dimension.length).expect("array dimensions are nonnegative")
        })
        .collect::<Vec<_>>();
    nest_array_level(values, &lengths)
}

fn nest_array_level(values: Vec<JsonValue>, lengths: &[usize]) -> JsonValue {
    if lengths.len() <= 1 {
        return JsonValue::Array(values);
    }
    let Some((outer_length, inner_lengths)) = lengths.split_first() else {
        return JsonValue::Array(values);
    };
    let mut values = values.into_iter();
    let mut nested = Vec::with_capacity(*outer_length);
    let child_size = inner_lengths.iter().product::<usize>();
    for _ in 0..*outer_length {
        let child = values.by_ref().take(child_size).collect::<Vec<_>>();
        nested.push(nest_array_level(child, inner_lengths));
    }
    JsonValue::Array(nested)
}

/// Formats the one-dimensional JSON carrier using PostgreSQL array text
/// syntax for a known SQL element type.
#[doc(hidden)]
#[must_use]
pub fn format_text_array(value: &JsonValue, element_type: &DataType) -> Option<String> {
    let JsonValue::Array(values) = value else {
        return None;
    };
    let elements = values
        .iter()
        .map(|value| {
            if value.is_null() {
                return Some("NULL".to_owned());
            }
            let text = format_element(value, element_type)?;
            Some(quote_element(&text))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(format!("{{{}}}", elements.join(",")))
}

pub fn format_json_array_text(value: &JsonValue) -> Option<String> {
    let JsonValue::Array(values) = value else {
        return None;
    };
    let element_type = if values.is_empty() {
        DataType::Text
    } else if values
        .iter()
        .all(|value| matches!(value, JsonValue::Number(_)))
    {
        if values
            .iter()
            .any(|value| matches!(value, JsonValue::Number(number) if number.is_f64()))
        {
            DataType::Float
        } else {
            DataType::BigInt
        }
    } else if values.iter().all(JsonValue::is_boolean) {
        DataType::Boolean
    } else if values.iter().all(JsonValue::is_string) {
        DataType::Text
    } else {
        DataType::Json
    };
    format_text_array(value, &element_type)
}

fn format_element(value: &JsonValue, element_type: &DataType) -> Option<String> {
    Some(match (value, element_type) {
        (JsonValue::String(value), DataType::Extended(kind)) => kind
            .parse_text(value)
            .map_or_else(|_| value.clone(), |typed| typed.text()),
        (JsonValue::Object(_), DataType::Enum(descriptor)) => {
            cassie_core::types::EnumValue::storage_member_id(value)
                .and_then(|member_id| descriptor.member(member_id))
                .map(|member| member.label.clone())?
        }
        (JsonValue::String(value), _) => value.clone(),
        (JsonValue::Number(value), DataType::Float) => {
            cassie_core::types::float_text::format(value.as_f64()?)
        }
        (JsonValue::Number(value), _) => value.to_string(),
        (JsonValue::Bool(value), DataType::Boolean) => if *value { "t" } else { "f" }.to_owned(),
        (JsonValue::Bool(value), _) => value.to_string(),
        (
            JsonValue::Array(_) | JsonValue::Object(_),
            DataType::Json | DataType::Jsonb | DataType::Vector(_),
        ) => value.to_string(),
        (JsonValue::Array(_) | JsonValue::Object(_), _) => return None,
        (JsonValue::Null, _) => "NULL".to_owned(),
    })
}

fn quote_element(value: &str) -> String {
    if value.is_empty()
        || value.eq_ignore_ascii_case("NULL")
        || value.chars().any(|character| {
            cassie_core::types::array_value::is_array_space(character)
                || matches!(character, '{' | '}' | ',' | '"' | '\\')
        })
    {
        let mut quoted = String::with_capacity(value.len() + 2);
        quoted.push('"');
        for character in value.chars() {
            if matches!(character, '"' | '\\') {
                quoted.push('\\');
            }
            quoted.push(character);
        }
        quoted.push('"');
        quoted
    } else {
        value.to_owned()
    }
}

enum ArrayElement {
    Null,
    Value(String),
}

struct ParsedPostgresArray {
    dimensions: Vec<cassie_core::types::ArrayDimension>,
    elements: Vec<ArrayElement>,
}

struct PostgresArrayParser<'a> {
    characters: std::iter::Peekable<std::str::Chars<'a>>,
}

impl<'a> PostgresArrayParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            characters: input.chars().peekable(),
        }
    }

    fn parse(mut self) -> Result<ParsedPostgresArray, String> {
        skip_whitespace(&mut self.characters);
        let parsed = self.parse_level()?;
        skip_whitespace(&mut self.characters);
        if self.characters.next().is_some() {
            return Err("trailing data after PostgreSQL array literal".to_string());
        }
        Ok(parsed)
    }

    fn parse_level(&mut self) -> Result<ParsedPostgresArray, String> {
        if self.characters.next() != Some('{') {
            return Err("PostgreSQL array literal must begin with '{'".to_string());
        }
        skip_whitespace(&mut self.characters);
        if self.characters.peek() == Some(&'}') {
            self.characters.next();
            return Ok(ParsedPostgresArray {
                dimensions: Vec::new(),
                elements: Vec::new(),
            });
        }

        let mut children = Vec::new();
        let nested = self.characters.peek() == Some(&'{');
        loop {
            if (self.characters.peek() == Some(&'{')) != nested {
                return Err("multidimensional array levels must be rectangular".to_string());
            }
            if nested {
                children.push(self.parse_level()?);
            } else {
                let (value, quoted) = if self.characters.peek() == Some(&'"') {
                    (parse_quoted_element(&mut self.characters)?, true)
                } else {
                    parse_unquoted_element(&mut self.characters)?
                };
                children.push(ParsedPostgresArray {
                    dimensions: Vec::new(),
                    elements: vec![if !quoted && value.eq_ignore_ascii_case("NULL") {
                        ArrayElement::Null
                    } else {
                        ArrayElement::Value(value)
                    }],
                });
            }
            skip_whitespace(&mut self.characters);
            match self.characters.next() {
                Some(',') => {
                    skip_whitespace(&mut self.characters);
                    if self.characters.peek().is_none() || self.characters.peek() == Some(&'}') {
                        return Err("empty PostgreSQL array element".to_string());
                    }
                }
                Some('}') => break,
                _ => return Err("invalid PostgreSQL array delimiter".to_string()),
            }
        }

        if nested {
            let Some(first_child) = children.first() else {
                return Err("multidimensional array levels must be rectangular".to_string());
            };
            let child_dimensions = first_child.dimensions.clone();
            if child_dimensions.is_empty()
                || children
                    .iter()
                    .any(|child| child.dimensions != child_dimensions)
            {
                return Err("multidimensional array levels must be rectangular".to_string());
            }
            let mut dimensions = vec![dimension(children.len(), 1)?];
            dimensions.extend(child_dimensions);
            Ok(ParsedPostgresArray {
                dimensions,
                elements: children
                    .into_iter()
                    .flat_map(|child| child.elements)
                    .collect(),
            })
        } else {
            let elements: Vec<ArrayElement> = children
                .into_iter()
                .flat_map(|child| child.elements)
                .collect();
            Ok(ParsedPostgresArray {
                dimensions: vec![dimension(elements.len(), 1)?],
                elements,
            })
        }
    }
}

fn parse_dimension_prefix(
    input: &str,
) -> Result<(Vec<cassie_core::types::ArrayDimension>, &str), TextArrayError> {
    let mut cursor = 0;
    let mut dimensions = Vec::new();
    skip_ascii_whitespace(input.as_bytes(), &mut cursor);
    while input.as_bytes().get(cursor) == Some(&b'[') {
        let Some(relative_close) = input[cursor + 1..].find(']') else {
            break;
        };
        let close = cursor + 1 + relative_close;
        let descriptor = input[cursor + 1..close].trim();
        let Some((lower, upper)) = descriptor.split_once(':') else {
            break;
        };
        if !is_integer_bound(lower) || !is_integer_bound(upper) {
            break;
        }
        let lower_bound = lower.trim().parse::<i32>().map_err(|_| {
            TextArrayError::Invalid("invalid PostgreSQL array lower bound".to_string())
        })?;
        let upper_bound = upper.trim().parse::<i32>().map_err(|_| {
            TextArrayError::Invalid("invalid PostgreSQL array upper bound".to_string())
        })?;
        let length = i64::from(upper_bound) - i64::from(lower_bound) + 1;
        if length < 1 {
            return Err(TextArrayError::TypeInput(
                cassie_core::types::extended::TypeInputError::new(
                    "2202E",
                    "upper bound cannot be less than lower bound".to_string(),
                ),
            ));
        }
        cassie_core::types::array_bounds::check_dimension_bounds(lower_bound, length)
            .map_err(TextArrayError::TypeInput)?;
        dimensions.push(cassie_core::types::ArrayDimension {
            length: i32::try_from(length)
                .map_err(|_| TextArrayError::Invalid("array dimension exceeds INT4".to_string()))?,
            lower_bound,
        });
        cursor = close + 1;
        skip_ascii_whitespace(input.as_bytes(), &mut cursor);
    }
    if dimensions.is_empty() {
        return Ok((dimensions, input));
    }
    if input.as_bytes().get(cursor) != Some(&b'=') {
        return Err(TextArrayError::Invalid(
            "invalid PostgreSQL array dimension prefix".to_string(),
        ));
    }
    Ok((dimensions, &input[cursor + 1..]))
}

fn is_integer_bound(value: &str) -> bool {
    let value = value.trim();
    let digits = value
        .strip_prefix('+')
        .or_else(|| value.strip_prefix('-'))
        .unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn skip_ascii_whitespace(input: &[u8], cursor: &mut usize) {
    while input.get(*cursor).is_some_and(|byte| {
        char::from(*byte).is_ascii()
            && cassie_core::types::array_value::is_array_space(char::from(*byte))
    }) {
        *cursor += 1;
    }
}

fn parse_quoted_element(
    characters: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<String, String> {
    characters.next();
    let mut value = String::new();
    loop {
        match characters.next() {
            Some('"') => return Ok(value),
            Some('\\') => value.push(
                characters
                    .next()
                    .ok_or_else(|| "unterminated escape in PostgreSQL array".to_string())?,
            ),
            Some(character) => value.push(character),
            None => return Err("unterminated quoted PostgreSQL array element".to_string()),
        }
    }
}

/// Returns the text and whether an escape in it keeps `NULL` from being the null value.
fn parse_unquoted_element(
    characters: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<(String, bool), String> {
    let mut value = String::new();
    let mut escaped = false;
    let mut trailing_whitespace = String::new();
    loop {
        match characters.peek().copied() {
            Some(',' | '}') => break,
            Some('"' | '{') => {
                return Err("invalid character in unquoted PostgreSQL array element".to_string());
            }
            Some('\\') => {
                escaped = true;
                characters.next();
                value.push_str(&trailing_whitespace);
                trailing_whitespace.clear();
                value.push(
                    characters
                        .next()
                        .ok_or_else(|| "unterminated escape in PostgreSQL array".to_string())?,
                );
            }
            Some(character) if cassie_core::types::array_value::is_array_space(character) => {
                characters.next();
                trailing_whitespace.push(character);
            }
            Some(character) => {
                characters.next();
                value.push_str(&trailing_whitespace);
                trailing_whitespace.clear();
                value.push(character);
            }
            None => return Err("unterminated PostgreSQL array literal".to_string()),
        }
    }
    if value.is_empty() {
        Err("empty unquoted PostgreSQL array element".to_string())
    } else {
        Ok((value, escaped))
    }
}

fn skip_whitespace(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while characters
        .peek()
        .is_some_and(|character| cassie_core::types::array_value::is_array_space(*character))
    {
        characters.next();
    }
}

/// Integer and float elements report PostgreSQL's input-function errors:
/// `22P02` for syntax and `22003` for out-of-range values.
fn parse_numeric_element(
    text: &str,
    data_type: &DataType,
) -> Option<Result<JsonValue, TextArrayError>> {
    use cassie_core::types::integer::IntegerInputError;
    let (width, name) = match data_type {
        DataType::SmallInt => (cassie_core::types::IntegerWidth::I16, "smallint"),
        DataType::Int => (cassie_core::types::IntegerWidth::I32, "integer"),
        DataType::BigInt => (cassie_core::types::IntegerWidth::I64, "bigint"),
        DataType::Float => return Some(parse_float_element(text)),
        _ => return None,
    };
    let input_error = |sqlstate, message| {
        TextArrayError::TypeInput(cassie_core::types::extended::TypeInputError::new(
            sqlstate, message,
        ))
    };
    Some(
        cassie_core::types::integer::parse(text, width)
            .map(JsonValue::from)
            .map_err(|error| match error {
                IntegerInputError::Syntax => input_error(
                    "22P02",
                    format!("invalid input syntax for type {name}: \"{text}\""),
                ),
                IntegerInputError::Range => input_error(
                    "22003",
                    format!("value \"{text}\" is out of range for type {name}"),
                ),
            }),
    )
}

fn parse_float_element(text: &str) -> Result<JsonValue, TextArrayError> {
    use cassie_core::types::FloatInputError;
    let input_error = |sqlstate, message| {
        TextArrayError::TypeInput(cassie_core::types::extended::TypeInputError::new(
            sqlstate, message,
        ))
    };
    let parsed = cassie_core::types::float_input::parse(text).map_err(|error| match error {
        FloatInputError::Syntax => input_error(
            "22P02",
            format!("invalid input syntax for type double precision: \"{text}\""),
        ),
        FloatInputError::Range => input_error(
            "22003",
            format!("\"{text}\" is out of range for type double precision"),
        ),
    })?;
    Ok(serde_json::Number::from_f64(parsed).map_or_else(
        || {
            JsonValue::String(
                if parsed.is_nan() {
                    "NaN"
                } else if parsed.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                }
                .to_string(),
            )
        },
        JsonValue::Number,
    ))
}

fn parse_element(
    value: String,
    data_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<JsonValue, String> {
    let parsed = match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => value
            .trim()
            .parse::<i64>()
            .map(JsonValue::from)
            .map_err(|_| format!("invalid integer array element '{value}'")),
        DataType::ObjectId(_) => cassie_core::types::object_id::parse_oid_text(&value)
            .map(JsonValue::from)
            .map_err(|error| error.to_string()),
        DataType::Extended(kind) => kind
            .parse_text(&value)
            .map(|typed| typed.to_json())
            .map_err(|error| error.to_string()),
        DataType::Float => {
            let parsed = cassie_core::types::float_input::parse(&value)
                .map_err(|error| format!("{error}: '{value}'"))?;
            serde_json::Number::from_f64(parsed)
                .map(JsonValue::Number)
                .ok_or_else(|| "non-finite float array element".to_string())
        }
        DataType::Boolean => cassie_core::types::boolean::parse_text(&value)
            .map(JsonValue::Bool)
            .ok_or_else(|| format!("invalid boolean array element '{value}'")),
        DataType::Json | DataType::Jsonb => elements::parse_json_document(&value),
        DataType::Vector(_) => serde_json::from_str(&value)
            .map_err(|error| format!("invalid JSON array element: {error}")),
        DataType::Array(_) => Err("array-of-array types are not supported".to_string()),
        DataType::JsonPath => Err("JSONPATH arrays are not supported".to_string()),
        DataType::Domain(_) => Err("arrays of domain types are not supported".to_string()),
        DataType::Null
        | DataType::Enum(_)
        | DataType::Composite(_)
        | DataType::Name
        | DataType::Text
        | DataType::Char { .. }
        | DataType::Varchar { .. }
        | DataType::Uuid
        | DataType::Bytea
        | DataType::Date
        | DataType::Time
        | DataType::Timestamp => Ok(JsonValue::String(value)),
    }?;
    elements::normalize_element(parsed, data_type, canonical_bytea)
}

#[cfg(test)]
mod enum_element_tests;
#[cfg(test)]
mod text_array_candidate_tests;

#[cfg(test)]
mod tests {
    use super::{no_bytea, parse_text_array};
    use cassie_core::types::DataType;

    #[test]
    fn should_parse_postgres_text_array_quoted_escapes() {
        // Arrange
        let text = r#"{plain,"comma,value","escaped\"quote"}"#;

        // Act
        let values = parse_text_array(text, &DataType::Text, no_bytea).expect("parse array");

        // Assert
        assert_eq!(
            values,
            serde_json::json!(["plain", "comma,value", "escaped\"quote"])
        );
    }

    #[test]
    fn should_distinguish_postgres_array_null_spellings() {
        // Arrange
        let text = r#"{NULL,"NULL"}"#;

        // Act
        let values = parse_text_array(text, &DataType::Text, no_bytea).expect("parse array");

        // Assert
        assert_eq!(values, serde_json::json!([null, "NULL"]));
    }

    #[test]
    fn should_parse_postgres_integer_array_elements_as_numbers() {
        // Arrange
        let text = "{7,-8}";

        // Act
        let values = parse_text_array(text, &DataType::Int, no_bytea).expect("parse array");

        // Assert
        assert_eq!(values, serde_json::json!([7, -8]));
    }

    #[test]
    fn should_preserve_escaped_trailing_whitespace_in_unquoted_elements() {
        // Arrange
        let text = r"{value\ ,next}";

        // Act
        let values = parse_text_array(text, &DataType::Text, no_bytea).expect("parse array");

        // Assert
        assert_eq!(values, serde_json::json!(["value ", "next"]));
    }

    #[test]
    fn should_keep_json_array_text_input_compatible() {
        // Arrange
        let text = "[7,-8]";

        // Act
        let values = parse_text_array(text, &DataType::Int, no_bytea).expect("parse array");

        // Assert
        assert_eq!(values, serde_json::json!([7, -8]));
    }
}
