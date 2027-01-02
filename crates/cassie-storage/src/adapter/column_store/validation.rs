//! Corruption rules for column-authoritative rows.
//!
//! A live marker records the `RowSchema` version the row was written at. A
//! non-retired field introduced at or before that version must have a field
//! key; a field introduced later resolves from its default metadata. Any
//! violation is data corruption (`XX001`) that names the relation and row id.

use super::{collect_scan, key_encoding, CassieError, Midge, Query};
use crate::row_blob::{RowFieldMeta, RowSchema};

const VERSION_LEN: usize = 4;
const REVISION_LEN: usize = 8;
const MARKER_LEN: usize = VERSION_LEN + REVISION_LEN;

/// The SQLSTATE every column-store corruption reports.
pub(crate) const CORRUPTION_SQLSTATE: &str = "XX001";

/// Builds the `XX001` error for a corrupt column-store row.
pub(crate) fn corrupt_row(relation: &str, id: &str, detail: &str) -> CassieError {
    CassieError::diagnostic(
        CORRUPTION_SQLSTATE,
        format!("column table '{relation}' row '{id}' is corrupt: {detail}"),
    )
}

/// Encodes the live-marker value: the row's schema version (`u32`) followed by
/// its write revision (`u64`), both big-endian.
///
/// The revision changes on every write, so a REPEATABLE READ fence over the
/// marker key observes a concurrent update that leaves the schema unchanged.
pub(crate) fn encode_marker(schema_version: u32, revision: u64) -> Vec<u8> {
    let mut marker = Vec::with_capacity(MARKER_LEN);
    marker.extend_from_slice(&schema_version.to_be_bytes());
    marker.extend_from_slice(&revision.to_be_bytes());
    marker
}

/// Decodes a live-marker value into the schema version the row was written at.
///
/// # Errors
///
/// Returns `XX001` when the marker is not a `u32` version and a `u64` revision.
pub(crate) fn decode_marker(relation: &str, id: &str, raw: &[u8]) -> Result<u32, CassieError> {
    decode_marker_parts(relation, id, raw).map(|(version, _)| version)
}

/// Decodes a live marker into its schema version and write revision.
///
/// # Errors
///
/// Returns `XX001` when the marker has the wrong length.
pub(crate) fn decode_marker_parts(
    relation: &str,
    id: &str,
    raw: &[u8],
) -> Result<(u32, u64), CassieError> {
    let wrong_length = || {
        corrupt_row(
            relation,
            id,
            &format!(
                "live marker holds {} bytes instead of {MARKER_LEN}",
                raw.len()
            ),
        )
    };
    if raw.len() != MARKER_LEN {
        return Err(wrong_length());
    }
    let (version, revision) = raw.split_at(VERSION_LEN);
    let version = u32::from_be_bytes(version.try_into().map_err(|_| wrong_length())?);
    let revision = u64::from_be_bytes(revision.try_into().map_err(|_| wrong_length())?);
    Ok((version, revision))
}

/// Encodes the deleted-marker value: the revision of the delete, big-endian.
pub(crate) fn encode_deleted_marker(revision: u64) -> Vec<u8> {
    revision.to_be_bytes().to_vec()
}

/// Decodes a deleted-marker value.
pub(crate) fn decode_deleted_marker(
    relation: &str,
    id: &str,
    raw: &[u8],
) -> Result<u64, CassieError> {
    <[u8; REVISION_LEN]>::try_from(raw)
        .map(u64::from_be_bytes)
        .map_err(|_| {
            corrupt_row(
                relation,
                id,
                &format!(
                    "deleted marker holds {} bytes instead of {REVISION_LEN}",
                    raw.len()
                ),
            )
        })
}

/// Whether a row written at `marker_version` must store a value for `field`.
pub(crate) fn field_is_required(field: &RowFieldMeta, marker_version: u32) -> bool {
    !field.retired && field.added_version <= marker_version
}

/// The `XX001` error for a required field key that is absent.
pub(crate) fn missing_field(relation: &str, id: &str, field: &RowFieldMeta) -> CassieError {
    corrupt_row(
        relation,
        id,
        &format!(
            "live marker has no value for field '{}' (field id {})",
            field.name, field.field_id
        ),
    )
}

/// Decodes one stored field value, mapping a decode or type failure to `XX001`.
///
/// Resource, cancellation and diagnostic errors pass through unchanged.
///
/// # Errors
///
/// Returns `XX001` when the stored bytes do not decode as the declared type.
pub(crate) fn decode_field(
    relation: &str,
    id: &str,
    field: &RowFieldMeta,
    raw: &[u8],
    hooks: &crate::adapter::StorageValueHooks,
) -> Result<Option<serde_json::Value>, CassieError> {
    let expanded = match super::compression::expand_column_field(raw) {
        Ok(expanded) => expanded,
        Err(CassieError::Parse(detail)) => {
            return Err(corrupt_row(
                relation,
                id,
                &format!("field '{}' does not expand: {detail}", field.name),
            ))
        }
        Err(other) => return Err(other),
    };
    crate::row_blob::decode_compact_field_value(&field.data_type, &expanded, hooks.decode_json)
        .map_err(CassieError::from)
        .map_err(|error| field_decode_error(relation, id, field, error))
}

/// Maps malformed stored field data to a contextual `XX001` diagnostic while
/// preserving query-control and other operational errors.
pub(crate) fn field_decode_error(
    relation: &str,
    id: &str,
    field: &RowFieldMeta,
    error: CassieError,
) -> CassieError {
    match error {
        CassieError::Parse(detail)
        | CassieError::Codec(crate::StorageCodecError::InvalidEncoding(detail)) => corrupt_row(
            relation,
            id,
            &format!("field '{}' does not decode: {detail}", field.name),
        ),
        other => other,
    }
}

impl Midge {
    /// Rejects orphan field keys before a table scan or authority rewrite.
    /// Reads from the caller's transaction so markers and fields share a snapshot.
    pub(crate) fn validate_column_store_field_markers(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        row_schema: &RowSchema,
        check: impl FnMut() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        self.validate_field_markers(
            tx,
            relation,
            row_schema,
            row_schema.fields.iter().filter(|field| !field.retired),
            check,
        )
    }

    /// Rejects orphan field keys among the fields a complete-source scan reads
    /// (owner decision D1): the scan validates the fields it selects plus the
    /// markers it walks. An orphan in an unread field is found when that field
    /// is read and by `cassie verify`.
    pub(crate) fn validate_selected_column_store_field_markers(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        row_schema: &RowSchema,
        selection: &super::field_selection::ColumnFieldSelection,
        check: impl FnMut() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        self.validate_field_markers(
            tx,
            relation,
            row_schema,
            selection.fields(row_schema),
            check,
        )
    }

    pub(in crate::adapter) fn validate_field_markers<'a>(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        row_schema: &RowSchema,
        fields: impl Iterator<Item = &'a RowFieldMeta>,
        mut check: impl FnMut() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        for field in fields {
            check()?;
            let prefix = Self::column_store_field_prefix(row_schema.relation_id, field.field_id);
            let mut scan = tx
                .scan(&Query::new().prefix(prefix.clone().into()))
                .map_err(CassieError::from)?;
            loop {
                check()?;
                let Some(entry) = scan.next() else {
                    break;
                };
                self.record_column_validation_read();
                check()?;
                let (key, _) = entry.map_err(CassieError::from)?;
                let Some(id) = key_encoding::utf8_suffix_after_prefix(&key, &prefix) else {
                    continue;
                };
                self.record_column_validation_read();
                let marker = tx
                    .get(&Self::column_store_row_key(row_schema.relation_id, &id))
                    .map_err(CassieError::from)?;
                check()?;
                if marker.is_none() {
                    return Err(corrupt_row(
                        relation,
                        &id,
                        &format!(
                            "field '{}' has a value but the row has no live marker",
                            field.name
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Reads one field of a column row and validates it against the marker.
    ///
    /// Returns `None` when the value is SQL NULL for a JSON column, or when
    /// the field postdates the row and resolves from default metadata.
    ///
    /// # Errors
    ///
    /// Returns `XX001` when a required field key is absent or does not decode.
    pub(crate) fn read_column_store_field(
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        id: &str,
        row_schema: &RowSchema,
        marker_version: u32,
        field: &RowFieldMeta,
    ) -> Result<Option<serde_json::Value>, CassieError> {
        let raw = tx
            .get(&Self::column_store_field_key(
                row_schema.relation_id,
                field.field_id,
                id,
            ))
            .map_err(CassieError::from)?;
        match raw {
            Some(raw) => decode_field(relation, id, field, &raw, tx.value_hooks()),
            None if field_is_required(field, marker_version) => {
                Err(missing_field(relation, id, field))
            }
            None => Ok(None),
        }
    }

    /// Fails with `XX001` when any non-retired field key exists for a row
    /// that has no live marker.
    ///
    /// # Errors
    ///
    /// Returns `XX001` for an orphan field key and storage errors otherwise.
    pub(crate) fn reject_orphan_column_store_fields(
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        id: &str,
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        for field in row_schema.fields.iter().filter(|field| !field.retired) {
            let present = tx
                .get(&Self::column_store_field_key(
                    row_schema.relation_id,
                    field.field_id,
                    id,
                ))
                .map_err(CassieError::from)?
                .is_some();
            if present {
                return Err(corrupt_row(
                    relation,
                    id,
                    &format!(
                        "field '{}' has a value but the row has no live marker",
                        field.name
                    ),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn reject_row_store_keys_for_column_authority(
        tx: &crate::adapter::AdapterTransaction,
        relation: &str,
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        for (kind, prefix) in [
            ("row blob", Self::row_prefix(row_schema.relation_id)),
            ("legacy document", Self::doc_prefix(relation)),
        ] {
            let found = collect_scan(
                tx.scan(&Query::new().prefix(prefix.into()).limit(1))
                    .map_err(CassieError::from)?,
            )?;
            if !found.is_empty() {
                return Err(CassieError::diagnostic(
                    CORRUPTION_SQLSTATE,
                    format!(
                        "column table '{relation}' owns a {kind} key, which column tables must not hold"
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl Midge {
    /// Checks every row of a column table and returns one message per
    /// violation: a live marker missing a required field key, a field key
    /// without a live marker, a value that fails to decode, a malformed
    /// marker, or a row blob or legacy document key the table must not own.
    ///
    /// # Errors
    ///
    /// Returns storage errors; corruption is reported as violations.
    pub(crate) fn verify_column_store_rows(
        &self,
        collection: &str,
    ) -> Result<Vec<String>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let mut violations = Vec::new();
        let mut memory = Self::build_controls().reserve_query_memory(0)?;
        let live = Self::verify_column_markers(
            &tx,
            &collection,
            &row_schema,
            &mut violations,
            &mut memory,
        )?;
        Self::verify_column_values(&tx, &collection, &row_schema, &live, &mut violations)?;
        Self::verify_column_orphans(&tx, &collection, &row_schema, &live, &mut violations)?;
        Self::verify_no_row_store_keys(&tx, &collection, &row_schema, &mut violations)?;
        Ok(violations)
    }

    /// Collects the live rows and the schema version each was written at.
    fn verify_column_markers(
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
        violations: &mut Vec<String>,
        memory: &mut crate::adapter::QueryMemoryReservation,
    ) -> Result<std::collections::BTreeMap<String, u32>, CassieError> {
        let marker_prefix = Self::column_store_row_prefix(row_schema.relation_id);
        let mut live = std::collections::BTreeMap::new();
        for entry in tx
            .scan(&Query::new().prefix(marker_prefix.clone().into()))
            .map_err(CassieError::from)?
        {
            let (key, marker) = entry.map_err(CassieError::from)?;
            let Some(id) = key_encoding::utf8_suffix_after_prefix(&key, &marker_prefix) else {
                continue;
            };
            match decode_marker(collection, &id, &marker) {
                Ok(version) => {
                    // A map node can be half empty.
                    memory.try_grow(2 * std::mem::size_of::<(String, u32)>() + id.capacity())?;
                    live.insert(id, version);
                }
                Err(error) => violations.push(error.to_string()),
            }
        }
        Ok(live)
    }

    /// Reads every field of every live row, recording each `XX001` failure.
    fn verify_column_values(
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
        live: &std::collections::BTreeMap<String, u32>,
        violations: &mut Vec<String>,
    ) -> Result<(), CassieError> {
        for (id, marker_version) in live {
            for field in row_schema.fields.iter().filter(|field| !field.retired) {
                match Self::read_column_store_field(
                    tx,
                    collection,
                    id,
                    row_schema,
                    *marker_version,
                    field,
                ) {
                    Ok(_) => {}
                    Err(
                        error @ CassieError::Diagnostic {
                            sql_state: CORRUPTION_SQLSTATE,
                            ..
                        },
                    ) => {
                        violations.push(error.to_string());
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    /// Records every field key whose row has no live marker.
    fn verify_column_orphans(
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
        live: &std::collections::BTreeMap<String, u32>,
        violations: &mut Vec<String>,
    ) -> Result<(), CassieError> {
        for field in row_schema.fields.iter().filter(|field| !field.retired) {
            let field_prefix =
                Self::column_store_field_prefix(row_schema.relation_id, field.field_id);
            for entry in tx
                .scan(&Query::new().prefix(field_prefix.clone().into()))
                .map_err(CassieError::from)?
            {
                let (key, _) = entry.map_err(CassieError::from)?;
                let Some(id) = key_encoding::utf8_suffix_after_prefix(&key, &field_prefix) else {
                    continue;
                };
                if !live.contains_key(&id) {
                    let detail = format!(
                        "field '{}' has a value but the row has no live marker",
                        field.name
                    );
                    violations.push(corrupt_row(collection, &id, &detail).to_string());
                }
            }
        }
        Ok(())
    }

    /// Records a row blob or legacy document key, which column tables never own.
    fn verify_no_row_store_keys(
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
        row_schema: &RowSchema,
        violations: &mut Vec<String>,
    ) -> Result<(), CassieError> {
        for (kind, prefix) in [
            ("row blob", Self::row_prefix(row_schema.relation_id)),
            ("legacy document", Self::doc_prefix(collection)),
        ] {
            let found = collect_scan(
                tx.scan(&Query::new().prefix(prefix.into()).limit(1))
                    .map_err(CassieError::from)?,
            )?;
            if !found.is_empty() {
                violations.push(format!(
                    "column table '{collection}' owns a {kind} key, which column tables must not hold"
                ));
            }
        }
        Ok(())
    }
}

impl Midge {
    /// Key prefixes a column table must never own: its row-blob family and its
    /// legacy document family. Test and diagnostic support for the
    /// no-row-blob invariant.
    ///
    /// # Errors
    ///
    /// Returns an error when the collection is unknown.
    #[doc(hidden)]
    pub fn row_store_prefixes_for_diagnostics(
        &self,
        collection: &str,
    ) -> Result<Vec<Vec<u8>>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        Ok(vec![
            Self::row_prefix(row_schema.relation_id),
            Self::doc_prefix(&collection),
        ])
    }

    /// Runs the column-store verifier and returns its violation messages.
    ///
    /// # Errors
    ///
    /// Returns storage errors; corruption is reported as messages.
    #[doc(hidden)]
    pub fn verify_column_store_for_diagnostics(
        &self,
        collection: &str,
    ) -> Result<Vec<String>, CassieError> {
        self.verify_column_store_rows(collection)
    }
}

#[cfg(test)]
mod tests {
    use super::{CassieError, Midge};
    use std::cell::Cell;

    #[test]
    fn should_check_interruption_between_column_field_validation_entries() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory Midge");
        midge.ensure_families_ready().expect("families");
        let schema = cassie_core::types::Schema {
            fields: vec![cassie_core::types::FieldSchema {
                name: "label".to_owned(),
                data_type: cassie_core::types::DataType::Text,
                nullable: true,
            }],
        };
        let metadata = crate::catalog::CollectionMeta::new_with_storage_mode(
            "checked_fields",
            None,
            crate::catalog::CollectionStorageMode::ColumnStore,
        );
        midge
            .create_collection_with_meta("checked_fields", &schema, &metadata)
            .expect("column table");
        for id in ["a", "b"] {
            midge
                .put_document(
                    "checked_fields",
                    Some(id.to_owned()),
                    serde_json::json!({"label": id}),
                )
                .expect("seed");
        }
        let row_schema = midge.row_schema("checked_fields").expect("row schema");
        let tx = midge
            .begin_data_readonly_tx_for("checked_fields")
            .expect("snapshot");
        let checks = Cell::new(0);

        // Act
        let result =
            midge.validate_column_store_field_markers(&tx, "checked_fields", &row_schema, || {
                checks.set(checks.get() + 1);
                if checks.get() == 3 {
                    Err(CassieError::QueryCanceled)
                } else {
                    Ok(())
                }
            });

        // Assert
        assert!(matches!(result, Err(CassieError::QueryCanceled)));
        assert_eq!(checks.get(), 3);
    }
    #[test]
    fn should_stop_a_callback_scan_without_preflighting_unvisited_fields() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory Midge");
        midge.ensure_families_ready().expect("families");
        let schema = cassie_core::types::Schema {
            fields: vec![cassie_core::types::FieldSchema {
                name: "label".to_owned(),
                data_type: cassie_core::types::DataType::Text,
                nullable: true,
            }],
        };
        let metadata = crate::catalog::CollectionMeta::new_with_storage_mode(
            "bounded_callback",
            None,
            crate::catalog::CollectionStorageMode::ColumnStore,
        );
        midge
            .create_collection_with_meta("bounded_callback", &schema, &metadata)
            .expect("column table");
        for id in ["a", "b", "c"] {
            midge
                .put_document(
                    "bounded_callback",
                    Some(id.to_owned()),
                    serde_json::json!({"label": id}),
                )
                .expect("seed");
        }
        let schema = midge.row_schema("bounded_callback").expect("row schema");
        midge
            .raw_put(
                crate::adapter::StorageFamily::Data,
                &Midge::column_store_field_key(
                    schema.relation_id,
                    schema.fields[0].field_id,
                    "orphan",
                ),
                b"\x05orphan",
            )
            .expect("unvisited orphan");
        let controls = crate::adapter::request_test_support::TestRequest::default();
        let marker_reads = midge.query_scan_entries_for_diagnostics();
        let validation_reads = midge.column_validation_reads_for_diagnostics();

        // Act
        let emitted = midge.scan_rows_until_with_traversal::<CassieError, _>(
            "bounded_callback",
            crate::adapter::RowDecode::Full,
            crate::adapter::RowTraversal::VisitedRows,
            &controls.context(),
            |_| Ok(false),
        );

        // Assert
        assert_eq!(emitted.expect("first row before orphan"), 1);
        assert_eq!(midge.query_scan_entries_for_diagnostics() - marker_reads, 1);
        assert_eq!(
            midge.column_validation_reads_for_diagnostics(),
            validation_reads
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_reject_unvisited_orphans_before_a_complete_cursor_returns_rows() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory Midge");
        midge.ensure_families_ready().expect("families");
        let schema = cassie_core::types::Schema {
            fields: vec![cassie_core::types::FieldSchema {
                name: "label".to_owned(),
                data_type: cassie_core::types::DataType::Text,
                nullable: true,
            }],
        };
        let metadata = crate::catalog::CollectionMeta::new_with_storage_mode(
            "complete_cursor",
            None,
            crate::catalog::CollectionStorageMode::ColumnStore,
        );
        midge
            .create_collection_with_meta("complete_cursor", &schema, &metadata)
            .expect("column table");
        midge
            .put_document(
                "complete_cursor",
                Some("a".to_owned()),
                serde_json::json!({"label": "a"}),
            )
            .expect("live row");
        let schema = midge.row_schema("complete_cursor").expect("row schema");
        midge
            .raw_put(
                crate::adapter::StorageFamily::Data,
                &Midge::column_store_field_key(schema.relation_id, schema.fields[0].field_id, "z"),
                b"\x05orphan",
            )
            .expect("unvisited orphan");
        let controls = crate::adapter::request_test_support::TestRequest::default();
        let before = midge.column_validation_reads_for_diagnostics();
        let mut cursor = midge
            .open_row_cursor("complete_cursor", crate::adapter::RowDecode::Full)
            .expect("open")
            .expect("cursor");

        // Act
        let result = cursor.next_accounted_document(&midge, &controls.context());

        // Assert
        assert!(matches!(
            result,
            Err(CassieError::Diagnostic {
                sql_state: "XX001",
                ..
            })
        ));
        assert_eq!(
            midge.column_validation_reads_for_diagnostics() - before,
            4,
            "two field entries and two owner-marker lookups"
        );
        assert_eq!(midge.query_scan_entries_for_diagnostics(), 0);
        drop(cursor);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
