//! What a transaction has staged for one row.

use cassie_core::types::packed_document::PackedDocument;
use cassie_runtime::CassieError;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TransactionRowChange {
    Upsert(PackedDocument),
    Delete,
}

impl TransactionRowChange {
    pub(super) fn upsert(payload: &serde_json::Value) -> Result<Self, CassieError> {
        Ok(Self::Upsert(PackedDocument::pack(payload)?))
    }

    pub(super) fn upsert_owned(payload: serde_json::Value) -> Result<Self, CassieError> {
        Ok(Self::Upsert(PackedDocument::pack_owned(payload)?))
    }
}
