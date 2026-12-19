//! Engine adapters over the JSON document codec in `cassie_expressions::json::document`.

use super::QueryError;
use cassie_expressions::json::document as codec;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

pub(super) use codec::RawObject;

pub(super) fn parse_object(document: &str) -> Result<RawObject, QueryError> {
    codec::parse_object(document).map_err(QueryError::from)
}

pub(super) fn object_field(
    document: &str,
    requested: &str,
) -> Result<Option<Box<RawValue>>, QueryError> {
    codec::object_field(document, requested).map_err(QueryError::from)
}

pub(super) fn parse_array(document: &str) -> Result<Vec<Box<RawValue>>, QueryError> {
    codec::parse_array(document).map_err(QueryError::from)
}

pub(super) fn parse_value(document: &str) -> Result<Box<RawValue>, QueryError> {
    codec::parse_value(document).map_err(QueryError::from)
}

pub(super) fn raw_value(value: String) -> Result<Box<RawValue>, QueryError> {
    codec::raw_value(value).map_err(QueryError::from)
}

pub(super) fn format_object(fields: BTreeMap<String, Box<RawValue>>) -> Result<String, QueryError> {
    codec::format_object(fields).map_err(QueryError::from)
}

pub(super) fn format_array(values: Vec<Box<RawValue>>) -> Result<String, QueryError> {
    codec::format_array(values).map_err(QueryError::from)
}

pub(super) fn format_value(value: &RawValue) -> Result<String, QueryError> {
    codec::format_value(value).map_err(QueryError::from)
}
