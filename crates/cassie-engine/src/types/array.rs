//! Engine adapter for the shared array codec: supplies the storage BYTEA codec.

use cassie_core::types::DataType;
use cassie_expressions::values::array as codec;
use serde_json::Value as JsonValue;

pub(crate) use codec::{format_json_array_text, parse_json_document};
pub use codec::{format_text_array, ParsedTextArray, ParsedTextArrayElement, TextArrayError};

fn canonical_bytea_element(text: &str) -> Result<String, String> {
    crate::midge::row_blob::canonical_bytea_text(text).map_err(|error| error.to_string())
}

#[doc(hidden)]
pub fn parse_text_array(
    input: &str,
    element_type: &DataType,
) -> Result<JsonValue, TextArrayError> {
    codec::parse_text_array(input, element_type, canonical_bytea_element)
}

#[doc(hidden)]
pub fn parse_sql_text_array(
    input: &str,
    element_type: &DataType,
) -> Result<ParsedTextArray, TextArrayError> {
    codec::parse_sql_text_array(input, element_type, canonical_bytea_element)
}

#[doc(hidden)]
pub fn parse_text_array_with_dimensions(
    input: &str,
    element_type: &DataType,
) -> Result<ParsedTextArray, TextArrayError> {
    codec::parse_text_array_with_dimensions(input, element_type, canonical_bytea_element)
}

#[cfg(test)]
#[path = "array/input_contract_tests.rs"]
mod input_contract_tests;
