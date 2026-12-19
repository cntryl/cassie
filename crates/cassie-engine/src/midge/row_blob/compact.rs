//! Compact authoritative-field codecs, mapping storage codec errors to engine errors.

use crate::app::CassieError;
use crate::types::DataType;

pub(crate) fn encode_compact_value(
    data_type: &DataType,
    value: &serde_json::Value,
) -> Result<Vec<u8>, CassieError> {
    cassie_storage::row_blob::encode_compact_value(data_type, value)
        .map_err(super::map_row_value_error)
}
