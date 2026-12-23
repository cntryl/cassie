use std::collections::{HashSet, VecDeque};
use std::mem::size_of;

use crate::adapter::CassieError;
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use crate::row_blob::RowSchema;
use cassie_core::request::accounted::json;
use cassie_core::types::DataType;

use super::DocumentRef;

/// One decoded storage row coupled to the query-memory reservation that owns it.
///
/// The wrapper is intentionally move-only. A merge cursor can retain a persisted lookahead row
/// without creating an accounting gap, then move both the row and its reservation downstream.
pub struct AccountedDocument {
    document: DocumentRef,
    reservation: QueryMemoryReservation,
}

impl AccountedDocument {
    ///
    /// # Errors
    /// Returns an error if the retained page exceeds the request memory budget.
    pub fn try_build(
        controls: &StorageRequestContext<'_>,
        retained_bytes: usize,
        build: impl FnOnce() -> Result<DocumentRef, CassieError>,
    ) -> Result<Self, CassieError> {
        Self::try_build_optional(controls, retained_bytes, || build().map(Some))?.ok_or_else(|| {
            CassieError::Execution("accounted document builder returned no document".to_owned())
        })
    }

    pub(super) fn try_build_optional(
        controls: &StorageRequestContext<'_>,
        retained_bytes: usize,
        build: impl FnOnce() -> Result<Option<DocumentRef>, CassieError>,
    ) -> Result<Option<Self>, CassieError> {
        let reservation = controls.reserve_query_memory(retained_bytes)?;
        let Some(document) = build()? else {
            return Ok(None);
        };
        Self::from_reserved_document(document, reservation).map(Some)
    }

    pub(super) fn from_reserved_document(
        document: DocumentRef,
        reservation: QueryMemoryReservation,
    ) -> Result<Self, CassieError> {
        let actual_bytes = Self::estimated_retained_bytes(&document)?;
        Self::from_reserved_bytes(document, reservation, actual_bytes)
    }

    pub(crate) fn try_build_fresh_decode_optional(
        controls: &StorageRequestContext<'_>,
        retained_bytes: usize,
        build: impl FnOnce() -> Result<Option<DocumentRef>, CassieError>,
    ) -> Result<Option<Self>, CassieError> {
        let reservation = controls.reserve_query_memory(retained_bytes)?;
        let Some(document) = build()? else {
            return Ok(None);
        };
        Self::from_reserved_decoded_document(document, reservation).map(Some)
    }

    pub(super) fn from_reserved_decoded_document(
        document: DocumentRef,
        reservation: QueryMemoryReservation,
    ) -> Result<Self, CassieError> {
        let actual_bytes = checked_sum(&[
            size_of::<AccountedDocument>(),
            document.id.len(),
            json::retained_decoded_bytes(&document.payload)?,
        ])?;
        Self::from_reserved_bytes(document, reservation, actual_bytes)
    }

    fn from_reserved_bytes(
        document: DocumentRef,
        mut reservation: QueryMemoryReservation,
        actual_bytes: usize,
    ) -> Result<Self, CassieError> {
        if actual_bytes > reservation.bytes() {
            reservation.try_grow(actual_bytes - reservation.bytes())?;
        } else {
            reservation.shrink_to(actual_bytes);
        }
        Ok(Self {
            document,
            reservation,
        })
    }

    #[must_use]
    pub const fn document(&self) -> &DocumentRef {
        &self.document
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.document().id
    }

    #[must_use]
    pub const fn accounted_bytes(&self) -> usize {
        self.reservation.bytes()
    }

    /// Estimates the bytes retained by a staged or already-decoded document.
    ///
    /// # Errors
    ///
    /// Returns a resource-limit error when the retained-size calculation overflows.
    pub fn estimated_retained_bytes(document: &DocumentRef) -> Result<usize, CassieError> {
        document_retained_bytes(document)
    }

    #[must_use]
    pub fn into_parts(self) -> (DocumentRef, QueryMemoryReservation) {
        (self.document, self.reservation)
    }

    pub(super) fn into_unaccounted_document(self) -> DocumentRef {
        let (document, reservation) = self.into_parts();
        drop(reservation);
        document
    }
}

impl std::fmt::Debug for AccountedDocument {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccountedDocument")
            .field("document", &self.document)
            .field("reservation", &self.reservation)
            .field("accounted_bytes", &self.accounted_bytes())
            .finish()
    }
}

/// A bounded storage page whose rows retain their individual reservations when popped.
#[derive(Debug, Default)]
pub struct AccountedDocumentPage {
    documents: VecDeque<AccountedDocument>,
    has_more: bool,
}

impl AccountedDocumentPage {
    pub(super) fn from_documents(documents: Vec<AccountedDocument>, has_more: bool) -> Self {
        Self {
            documents: documents.into(),
            has_more,
        }
    }

    #[must_use]
    pub fn pop_document(&mut self) -> Option<AccountedDocument> {
        self.documents.pop_front()
    }

    #[must_use]
    pub const fn has_more(&self) -> bool {
        self.has_more
    }
}

pub(crate) fn provisional_document_bytes(
    row_schema: &RowSchema,
    projection: Option<&HashSet<String>>,
    include_historical_aliases: bool,
    raw_key_bytes: usize,
    raw_value: impl StoredValue,
) -> Result<usize, CassieError> {
    provisional_page_bytes(
        &mut None,
        row_schema,
        projection,
        include_historical_aliases,
        raw_key_bytes,
        raw_value,
    )
}

/// The stored bytes that a decode is admitted for.
pub(crate) trait StoredValue: Copy {
    fn size(self) -> usize;

    /// The bound for a JSON column among the bytes.
    fn decoded_json_bytes(self) -> Result<usize, CassieError>;
}

impl StoredValue for &[u8] {
    fn size(self) -> usize {
        self.len()
    }

    fn decoded_json_bytes(self) -> Result<usize, CassieError> {
        Ok(json::embedded_text_bytes(self)?)
    }
}

/// Bytes of a known length that are not at hand.
impl StoredValue for usize {
    fn size(self) -> usize {
        self
    }

    fn decoded_json_bytes(self) -> Result<usize, CassieError> {
        Ok(json::serialized_decode_bytes(self)?)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProvisionalTerms {
    /// The largest expansion of a column other than JSON.
    expansion_factor: usize,
    /// The most output names of one JSON column.
    json_names: usize,
    field_overhead: usize,
}

#[cfg(test)]
thread_local! {
    pub(super) static TERM_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn provisional_page_bytes(
    terms: &mut Option<ProvisionalTerms>,
    row_schema: &RowSchema,
    projection: Option<&HashSet<String>>,
    include_historical_aliases: bool,
    raw_key_bytes: usize,
    raw_value: impl StoredValue,
) -> Result<usize, CassieError> {
    if let Some(terms) = terms {
        let decoded_payload = terms.decoded_payload(raw_value)?;
        return provisional_total(raw_key_bytes, decoded_payload, terms.field_overhead);
    }
    #[cfg(test)]
    TERM_BUILDS.set(TERM_BUILDS.get() + 1);

    let is_json = |data_type: &DataType| matches!(data_type, DataType::Json | DataType::Jsonb);
    let json_names = row_schema
        .fields
        .iter()
        .filter(|field| is_json(&field.data_type))
        .map(|field| decoded_field_name_count(field, projection, include_historical_aliases))
        .max()
        .unwrap_or(0);
    let expansion_factor = row_schema
        .fields
        .iter()
        .filter(|field| !is_json(&field.data_type))
        .map(|field| {
            let output_names =
                decoded_field_name_count(field, projection, include_historical_aliases);
            checked_mul(decode_expansion_factor(&field.data_type), output_names)
        })
        .try_fold(0usize, |largest, factor| {
            factor.map(|factor| largest.max(factor))
        })?;
    let mut entries = 0usize;
    let names = row_schema.fields.iter().try_fold(0usize, |bytes, field| {
        let output_names = decoded_field_name_count(field, projection, include_historical_aliases);
        if output_names == 0 {
            return Ok(bytes);
        }
        entries = checked_add(entries, output_names)?;
        let aliases = if include_historical_aliases {
            field
                .aliases
                .iter()
                .filter(|alias| {
                    projection.is_some_and(|fields| {
                        fields.contains(
                            &cassie_sql::column_identifier::ColumnIdentifierPath::from_field_name(
                                alias,
                            )
                            .lookup_key(),
                        )
                    })
                })
                .try_fold(0usize, |total, alias| checked_add(total, alias.len()))?
        } else {
            0
        };
        checked_add(bytes, checked_add(field.name.len(), aliases)?)
    })?;
    let field_overhead = if entries == 0 {
        0
    } else {
        checked_add(json::retained_map_bytes(entries)?, names)?
    };
    let resolved = ProvisionalTerms {
        expansion_factor,
        json_names,
        field_overhead,
    };
    let decoded_payload = resolved.decoded_payload(raw_value)?;
    let total = provisional_total(raw_key_bytes, decoded_payload, field_overhead)?;
    *terms = Some(resolved);
    Ok(total)
}

impl ProvisionalTerms {
    fn decoded_payload(self, raw_value: impl StoredValue) -> Result<usize, CassieError> {
        let columns = checked_mul(raw_value.size(), self.expansion_factor)?;
        if self.json_names == 0 {
            return Ok(columns);
        }
        checked_add(
            columns,
            checked_mul(raw_value.decoded_json_bytes()?, self.json_names)?,
        )
    }
}

fn provisional_total(
    raw_key_bytes: usize,
    decoded_payload: usize,
    field_overhead: usize,
) -> Result<usize, CassieError> {
    checked_sum(&[
        size_of::<AccountedDocument>(),
        raw_key_bytes,
        decoded_payload,
        size_of::<serde_json::Value>(),
        field_overhead,
    ])
}

fn decoded_field_name_count(
    field: &crate::row_blob::RowFieldMeta,
    projection: Option<&HashSet<String>>,
    include_historical_aliases: bool,
) -> usize {
    let Some(projection) = projection else {
        return usize::from(!field.retired);
    };
    let current_key =
        cassie_sql::column_identifier::ColumnIdentifierPath::from_field_name(&field.name)
            .lookup_key();
    let current_name = usize::from(!field.retired && projection.contains(&current_key));
    let aliases = if include_historical_aliases {
        field
            .aliases
            .iter()
            .filter(|alias| {
                projection.contains(
                    &cassie_sql::column_identifier::ColumnIdentifierPath::from_field_name(alias)
                        .lookup_key(),
                )
            })
            .count()
    } else {
        0
    };
    current_name.saturating_add(aliases)
}

pub(in crate::adapter) fn decode_expansion_factor(data_type: &DataType) -> usize {
    match data_type {
        DataType::Array(inner) => {
            let inner_factor = decode_expansion_factor(inner);
            if inner_factor > 40 {
                inner_factor
            } else {
                40
            }
        }
        DataType::Json | DataType::Jsonb => json::JSON_DECODE_EXPANSION_FACTOR,
        DataType::Composite(_) => {
            // The version, OID, revision and field count occupy 17 bytes. They
            // rebuild an outer envelope and up to four inner entries, including
            // the optional document-null slot list. Field backing, the list's
            // growth and nested JSON remain covered by the per-byte decode bound.
            let envelope = (5 * json::JSON_MAP_ENTRY_BYTES + 48).div_ceil(17);
            envelope.max(json::JSON_DECODE_EXPANSION_FACTOR)
        }
        DataType::Vector(_) => 10,
        DataType::Bytea => 3,
        _ => 2,
    }
}

fn document_retained_bytes(document: &DocumentRef) -> Result<usize, CassieError> {
    checked_sum(&[
        size_of::<AccountedDocument>(),
        document.id.len(),
        json::retained_bytes(&document.payload)?,
    ])
}

fn checked_sum(values: &[usize]) -> Result<usize, CassieError> {
    values
        .iter()
        .try_fold(0usize, |total, value| checked_add(total, *value))
}

fn checked_add(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_add(right).ok_or_else(accounting_overflow)
}

fn checked_mul(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_mul(right).ok_or_else(accounting_overflow)
}

fn accounting_overflow() -> CassieError {
    CassieError::ResourceLimit("controlled storage row accounting overflow".to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::mem::size_of;

    use serde_json::json;

    use crate::adapter::request_test_support::TestRequest;

    use super::{AccountedDocument, AccountedDocumentPage, DocumentRef};

    fn controls_with_budget(query_memory_budget_bytes: usize) -> TestRequest {
        TestRequest::with_budget(query_memory_budget_bytes)
    }

    #[test]
    fn should_charge_each_raw_size_for_the_selected_field_names() {
        // Arrange
        use cassie_core::types::{DataType, FieldSchema, Schema};
        use std::collections::HashSet;

        let mut schema = super::RowSchema::from_schema(&Schema {
            fields: vec![
                FieldSchema {
                    name: "Old.Dot".into(),
                    data_type: DataType::Bytea,
                    nullable: true,
                },
                FieldSchema {
                    name: "gone".into(),
                    data_type: DataType::Text,
                    nullable: true,
                },
            ],
        });
        schema.rename_field("Old.Dot", "live").expect("rename");
        assert!(schema.retire_field("gone"));
        let old = HashSet::from([r#""Old.Dot""#.to_owned()]);
        let retired = HashSet::from(["gone".to_owned()]);
        let all = HashSet::from([
            "live".to_owned(),
            r#""Old.Dot""#.to_owned(),
            "gone".to_owned(),
        ]);
        let entry = super::json::retained_map_bytes(1).expect("one node");
        let base = size_of::<AccountedDocument>() + size_of::<serde_json::Value>();
        // Each selected field charges its current name once plus projected aliases.
        // Retirement records the retired spelling itself as a historical alias.
        for (projection, historical, factor, overhead) in [
            (None, false, 3, entry + 4),
            (Some(&all), false, 3, entry + 4),
            (Some(&all), true, 6, entry + 4 + 7 + 4 + 4),
            (Some(&old), true, 3, entry + 4 + 7),
            (Some(&old), false, 0, 0),
            (Some(&retired), true, 2, entry + 4 + 4),
            (Some(&retired), false, 0, 0),
        ] {
            let mut terms = None;
            for (key, value) in [(7, 9), (101, 9), (7, 302), (1, 0)] {
                // Act
                let page = super::provisional_page_bytes(
                    &mut terms, &schema, projection, historical, key, value,
                );
                let single =
                    super::provisional_document_bytes(&schema, projection, historical, key, value);

                // Assert
                let expected = base + key + factor * value + overhead;
                assert_eq!(page.expect("page"), expected);
                assert_eq!(single.expect("single"), expected);
            }
        }
    }

    #[test]
    fn should_check_each_product_or_sum_after_the_first_row() {
        // Arrange
        use cassie_core::types::{DataType, FieldSchema, Schema};
        let schema = super::RowSchema::from_schema(&Schema {
            fields: vec![FieldSchema {
                name: "a".into(),
                data_type: DataType::Text,
                nullable: false,
            }],
        });
        let fixed = size_of::<AccountedDocument>()
            + size_of::<serde_json::Value>()
            + super::json::retained_map_bytes(1).expect("one node")
            + 1;
        let mut terms = None;

        // Act
        let first = super::provisional_page_bytes(&mut terms, &schema, None, false, 0, usize::MAX);
        let incomplete = terms.is_none();
        let first_sum =
            super::provisional_page_bytes(&mut terms, &schema, None, false, usize::MAX, 0);
        let after_sum = terms.is_none();
        let mut charge = |key, value| {
            super::provisional_page_bytes(&mut terms, &schema, None, false, key, value)
        };
        let small = charge(7, 9);
        let product = charge(0, usize::MAX / 2 + 1);
        let edge = charge(usize::MAX - fixed, 0);
        let sum = charge(usize::MAX - fixed + 1, 0);

        // Assert
        assert!(incomplete && after_sum);
        assert_eq!(small.expect("narrow"), fixed + 7 + 18);
        assert_eq!(edge.expect("last fitting charge"), usize::MAX);
        for result in [first, first_sum, product, sum] {
            assert!(
                matches!(result, Err(super::CassieError::ResourceLimit(message))
                if message == "controlled storage row accounting overflow")
            );
        }
    }

    #[test]
    fn should_pre_admit_the_composite_envelope_with_json_null_positions() {
        // Arrange
        use cassie_core::types::composite::{record_to_storage_json, RecordValue};
        use cassie_core::types::{DataType, Value};

        let record = RecordValue::anonymous(vec![
            (Value::Json(serde_json::Value::Null), DataType::Jsonb),
            (Value::Null, DataType::Jsonb),
        ]);
        let data_type = DataType::Composite(record.descriptor().clone());
        let document = record_to_storage_json(&record);
        let compact = crate::row_blob::encode_compact_value(&data_type, &document)
            .expect("composite payload");

        // Act
        let admitted = super::decode_expansion_factor(&data_type) * compact.len();

        // Assert
        assert!(admitted >= super::json::retained_bytes(&document).expect("composite backing"));
    }

    #[test]
    fn should_reserve_before_decoding_a_storage_document() {
        // Arrange
        let controls = controls_with_budget(7);
        let decode_calls = Cell::new(0);

        // Act
        let result = AccountedDocument::try_build(&controls.context(), 8, || {
            decode_calls.set(decode_calls.get() + 1);
            Ok(DocumentRef {
                id: "one".to_owned(),
                payload: json!({"value": 1}),
            })
        });

        // Assert
        assert!(result.is_err());
        assert_eq!(decode_calls.get(), 0);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_keep_a_popped_document_accounted_until_its_owner_drops_it() {
        // Arrange
        let controls = controls_with_budget(4096);
        let document = AccountedDocument::try_build(&controls.context(), 1024, || {
            Ok(DocumentRef {
                id: "one".to_owned(),
                payload: json!({"value": 1}),
            })
        })
        .expect("accounted document");
        let retained_bytes = document.accounted_bytes();
        let mut page = AccountedDocumentPage::from_documents(vec![document], false);

        // Act
        let popped = page.pop_document().expect("page document");

        // Assert
        assert!(page.pop_document().is_none());
        assert!(!page.has_more());
        assert_eq!(popped.id(), "one");
        assert_eq!(controls.current_query_memory_bytes(), retained_bytes);
        drop(popped);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
