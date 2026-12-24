//! Whether a projected read of a table can be answered by a column index.

use std::collections::HashSet;

use cassie_storage::adapter::ColumnBatchScanFallbackReason;

use crate::app::Cassie;
use crate::catalog::{IndexKind, IndexMeta};
use crate::executor::QueryError;
use crate::types::row_identity::is_row_identity_column;

/// What a column index does for a projected read.
pub(crate) enum ColumnIndexUse {
    /// None covers the fields.
    Absent,
    /// One covers them, but it is behind the rows of its table or could not be
    /// rebuilt. The row paths answer as if there were none, so that they hold
    /// no more rows than they need.
    Unused(ColumnBatchScanFallbackReason),
    /// Its segments answer the read.
    Current,
}

/// Looks up the column index that covers `fields`, and whether it is in use.
///
/// # Errors
///
/// Returns an error when the state of the index cannot be read.
pub(crate) fn column_index_use(
    cassie: &Cassie,
    collection: &str,
    fields: &[String],
) -> Result<ColumnIndexUse, QueryError> {
    let Some(index) = covering_column_index(cassie, collection, fields) else {
        return Ok(ColumnIndexUse::Absent);
    };
    Ok(cassie
        .midge
        .unused_column_index_reason(&index)?
        .map_or(ColumnIndexUse::Current, ColumnIndexUse::Unused))
}

pub(crate) fn has_covering_column_index(
    cassie: &Cassie,
    collection: &str,
    fields: &[String],
) -> bool {
    covering_column_index(cassie, collection, fields).is_some()
}

fn covering_column_index(
    cassie: &Cassie,
    collection: &str,
    fields: &[String],
) -> Option<IndexMeta> {
    let wanted = fields
        .iter()
        .filter(|field| !is_row_identity_column(field))
        .filter_map(|field| crate::sql::ColumnIdentifierPath::parse(field).ok())
        .map(|field| field.field_lookup_key())
        .collect::<HashSet<_>>();
    if wanted.is_empty() {
        return None;
    }
    cassie
        .catalog
        .list_indexes(collection)
        .into_iter()
        .find(|index| {
            index.kind == IndexKind::Column
                && wanted.iter().all(|field| {
                    index.normalized_fields().iter().any(|candidate| {
                        crate::sql::ColumnIdentifierPath::from_field_name(candidate).lookup_key()
                            == *field
                    })
                })
        })
}
