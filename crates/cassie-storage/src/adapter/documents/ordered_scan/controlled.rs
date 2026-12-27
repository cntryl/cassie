use std::collections::HashSet;
use std::mem::size_of;

use bytes::Bytes;

use crate::adapter::scan_read_ahead::{RawEntry, ReadAhead};
use crate::adapter::streaming_scans::{provisional_page_bytes, ProvisionalTerms};
use crate::adapter::AccountedDocument;
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use crate::row_blob::{RowDecodePlan, RowFieldMeta, RowSchema};
use cassie_core::request::accounted::Accounted;
use cassie_core::types::DataType;

use super::{CassieError, DocumentRef, Midge, OrderedRowBound, OrderedRowScanRequest, Query};

#[cfg(test)]
#[path = "controlled/tests.rs"]
mod tests;

pub struct ControlledOrderedRowCursor {
    tx: crate::adapter::DataReadTransaction,
    row_schema: RowSchema,
    projection: Option<HashSet<String>>,
    include_historical_aliases: bool,
    /// The payload decode and its charge, fixed with the schema and projection.
    decode_plan: RowDecodePlan,
    decode_terms: Option<ProvisionalTerms>,
    row: OrderedSource,
    doc: OrderedSource,
    reverse: bool,
    remaining: usize,
    _schema_memory: QueryMemoryReservation,
    _descriptor_memory: QueryMemoryReservation,
}

struct OrderedSource {
    prefix: Vec<u8>,
    lower: Option<Vec<u8>>,
    upper: Option<Vec<u8>>,
    last_key: Option<Accounted<Bytes>>,
    next: Option<AccountedRawEntry>,
    ahead: ReadAhead,
    exhausted: bool,
}

/// What both sources of one cursor read from.
struct OrderedRead<'a> {
    tx: &'a crate::adapter::AdapterTransaction,
    midge: &'a Midge,
    reverse: bool,
    /// Rows the cursor may still return; no scan reads more.
    remaining: usize,
}

struct AccountedRawEntry {
    id: String,
    raw: Bytes,
    _memory: QueryMemoryReservation,
}

impl Midge {
    ///
    /// # Errors
    /// Returns an error if the request is interrupted, row storage is unsupported, or cursor state cannot be admitted.
    pub fn open_controlled_ordered_row_cursor(
        &self,
        request: OrderedRowScanRequest<'_>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledOrderedRowCursor, CassieError> {
        check_controls(controls)?;
        // Loading catalog/schema descriptors remains the documented planning scope. The
        // retained execution clone is separately reserved before it is constructed.
        let collection = self.canonical_collection_name(request.collection);
        if self.collection_uses_column_store(&collection)? {
            return Err(CassieError::Unsupported(
                "ordered row cursors require row storage".to_string(),
            ));
        }
        let descriptor = self.row_schema(&collection)?;
        let schema_memory = controls.reserve_query_memory(row_schema_bytes(&descriptor)?)?;
        let row_schema = descriptor.clone();
        drop(descriptor);
        self.open_controlled_ordered_row_cursor_with_schema(
            OrderedRowScanRequest {
                collection: &collection,
                ..request
            },
            Accounted::from_admitted(row_schema, schema_memory),
            controls,
        )
    }

    pub(in crate::adapter) fn open_controlled_ordered_row_cursor_with_schema(
        &self,
        request: OrderedRowScanRequest<'_>,
        schema: Accounted<RowSchema>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledOrderedRowCursor, CassieError> {
        let tx = self.begin_data_readonly_tx_for(request.collection)?;
        Self::ordered_row_cursor_in_snapshot(request, schema, tx, controls)
    }

    /// Startup already owns the read transaction that selected the descriptor.
    /// Retain the schema against its own charge, separately from cursor scratch.
    pub(in crate::adapter) fn startup_ordered_row_cursor(
        collection: &str,
        schema: RowSchema,
        tx: crate::adapter::DataReadTransaction,
        controls: &StorageRequestContext<'_>,
        workspace: &StorageRequestContext<'_>,
    ) -> Result<(ControlledOrderedRowCursor, usize), CassieError> {
        let bytes = row_schema_bytes(&schema)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let cursor = Self::ordered_row_cursor_in_snapshot(
            OrderedRowScanRequest {
                collection,
                decode: crate::adapter::RowDecode::Full,
                start_bound: None,
                end_bound: None,
                reverse: false,
                limit: None,
            },
            Accounted::from_admitted(schema, memory),
            tx,
            workspace,
        )?;
        Ok((cursor, bytes))
    }

    fn ordered_row_cursor_in_snapshot(
        request: OrderedRowScanRequest<'_>,
        schema: Accounted<RowSchema>,
        tx: crate::adapter::DataReadTransaction,
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledOrderedRowCursor, CassieError> {
        let collection = request.collection;
        let projection_bytes = match &request.decode {
            crate::adapter::RowDecode::Full => 0,
            crate::adapter::RowDecode::Projected(fields)
            | crate::adapter::RowDecode::ProjectedHistorical(fields) => {
                fields.iter().try_fold(0usize, |bytes, field| {
                    add(
                        bytes,
                        add(field.len().checked_mul(3).ok_or_else(overflow)?, 256)?,
                    )
                })?
            }
        };
        let prefix_bytes = add(collection.len(), 32)?;
        let bound_bytes = [request.start_bound, request.end_bound]
            .into_iter()
            .flatten()
            .try_fold(0usize, |bytes, bound| {
                add(
                    bytes,
                    add(prefix_bytes, add(bound.id.len(), 1)?)?
                        .checked_mul(4)
                        .ok_or_else(overflow)?,
                )
            })?;
        let descriptor_bytes = add(
            size_of::<ControlledOrderedRowCursor>(),
            add(
                prefix_bytes.checked_mul(4).ok_or_else(overflow)?,
                add(bound_bytes, projection_bytes)?,
            )?,
        )?;
        let descriptor_memory = controls.reserve_query_memory(descriptor_bytes)?;
        let (projection, include_historical_aliases) = request.decode.into_projection();
        let row = OrderedSource::new(
            Self::row_prefix(schema.get().relation_id),
            request.start_bound,
            request.end_bound,
        );
        let doc = OrderedSource::new(
            Self::doc_prefix(collection),
            request.start_bound,
            request.end_bound,
        );
        check_controls(controls)?;
        let (row_schema, schema_memory) = schema.into_parts();
        let decode_plan = RowDecodePlan::new(
            &row_schema,
            projection.as_ref(),
            projection.is_some() && include_historical_aliases,
        );
        Ok(ControlledOrderedRowCursor {
            tx,
            row_schema,
            projection,
            include_historical_aliases,
            decode_plan,
            decode_terms: None,
            row,
            doc,
            reverse: request.reverse,
            remaining: request.limit.unwrap_or(usize::MAX),
            _schema_memory: schema_memory,
            _descriptor_memory: descriptor_memory,
        })
    }
}

impl ControlledOrderedRowCursor {
    pub(in crate::adapter) fn snapshot(&self) -> (&crate::adapter::AdapterTransaction, &RowSchema) {
        (&self.tx, &self.row_schema)
    }

    pub fn next_accounted_document(
        &mut self,
        midge: &Midge,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        check_controls(controls)?;
        if self.remaining == 0 {
            return Ok(None);
        }
        let read = OrderedRead {
            tx: &self.tx,
            midge,
            reverse: self.reverse,
            remaining: self.remaining,
        };
        self.row.fill(&read, controls)?;
        self.doc.fill(&read, controls)?;
        let selected = match (&self.row.next, &self.doc.next) {
            (None, None) => return Ok(None),
            (Some(_), None) => self.row.next.take(),
            (None, Some(_)) => self.doc.next.take(),
            (Some(row), Some(doc)) => match row.id.cmp(&doc.id) {
                std::cmp::Ordering::Equal => {
                    self.doc.next.take();
                    self.row.next.take()
                }
                std::cmp::Ordering::Less if !self.reverse => self.row.next.take(),
                std::cmp::Ordering::Greater if self.reverse => self.row.next.take(),
                _ => self.doc.next.take(),
            },
        }
        .expect("a selected ordered source has a lookahead row");
        let retained = provisional_page_bytes(
            &mut self.decode_terms,
            &self.row_schema,
            self.projection.as_ref(),
            self.include_historical_aliases,
            selected.id.len(),
            &selected.raw[..],
        )?;
        let AccountedRawEntry { id, raw, _memory } = selected;
        let document =
            AccountedDocument::try_build_fresh_decode_optional(controls, retained, || {
                let payload = self
                    .decode_plan
                    .decode(&raw, &self.tx.value_hooks().decode_json)
                    .map_err(crate::adapter::StorageError::from)?;
                Ok(Some(DocumentRef { id, payload }))
            })?;
        self.remaining -= 1;
        check_controls(controls)?;
        Ok(document)
    }
}

impl OrderedSource {
    fn new(
        prefix: Vec<u8>,
        start: Option<&OrderedRowBound>,
        end: Option<&OrderedRowBound>,
    ) -> Self {
        let lower =
            start.map(|bound| Midge::ordered_start_key(&prefix, &bound.id, bound.inclusive));
        let upper = end.map(|bound| Midge::ordered_end_key(&prefix, &bound.id, bound.inclusive));
        Self {
            prefix,
            lower,
            upper,
            last_key: None,
            next: None,
            ahead: ReadAhead::default(),
            exhausted: false,
        }
    }

    fn fill(
        &mut self,
        read: &OrderedRead<'_>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        while self.next.is_none() && !self.exhausted {
            check_controls(controls)?;
            let entry = match self.ahead.pop() {
                Some(entry) => Some(entry),
                None if self.ahead.ends_range() => None,
                None => self.read_page(read, controls)?,
            };
            let Some((key, raw)) = entry else {
                self.exhausted = true;
                break;
            };
            check_controls(controls)?;
            read.midge.record_query_scan_entry();
            if crate::adapter::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }
            self.last_key = Some(Accounted::try_new(controls.memory(), key.len(), || {
                key.clone()
            })?);
            let Some(suffix) = key.strip_prefix(self.prefix.as_slice()) else {
                continue;
            };
            let Ok(id) = std::str::from_utf8(suffix) else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            let bytes = add(
                size_of::<AccountedRawEntry>(),
                add(key.len(), add(raw.len(), id.len())?)?,
            )?;
            let memory = controls.reserve_query_memory(bytes)?;
            self.next = Some(AccountedRawEntry {
                id: id.to_owned(),
                raw,
                _memory: memory,
            });
        }
        Ok(())
    }

    /// Opens one scan after the last key and keeps the entries behind its first.
    fn read_page(
        &mut self,
        read: &OrderedRead<'_>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<RawEntry>, CassieError> {
        let lower_len = if read.reverse {
            self.lower.as_ref().map_or(0, Vec::len)
        } else {
            self.last_key
                .as_ref()
                .map_or(self.lower.as_ref().map_or(0, Vec::len), |key| {
                    key.get().len() + 1
                })
        };
        let upper_len = if read.reverse {
            self.last_key
                .as_ref()
                .map_or(self.upper.as_ref().map_or(0, Vec::len), |key| {
                    key.get().len()
                })
        } else {
            self.upper.as_ref().map_or(0, Vec::len)
        };
        let _query_memory =
            controls.reserve_query_memory(add(self.prefix.len(), add(lower_len, upper_len)?)?)?;
        let page = self.ahead.page_entries(1).min(read.remaining).max(1);
        let mut query = Query::new().prefix(self.prefix.clone().into()).limit(page);
        if read.reverse {
            if let Some(lower) = &self.lower {
                query = query.start_key(lower.clone().into());
            }
            if let Some(last) = &self.last_key {
                query = query.end_key(last.get().clone());
            } else if let Some(upper) = &self.upper {
                query = query.end_key(upper.clone().into());
            }
            query = query.reverse();
        } else {
            if let Some(last) = &self.last_key {
                let mut key = Vec::with_capacity(lower_len);
                key.extend_from_slice(last.get());
                key.push(0);
                query = query.start_key(key.into());
            } else if let Some(lower) = &self.lower {
                query = query.start_key(lower.clone().into());
            }
            if let Some(upper) = &self.upper {
                query = query.end_key(upper.clone().into());
            }
        }
        read.midge.record_query_scan_opened();
        let mut scan = read.tx.scan(&query).map_err(CassieError::from)?;
        let first = scan.next().transpose().map_err(CassieError::from)?;
        if first.is_some() {
            self.ahead.fill(&mut scan, page - 1, controls);
        }
        Ok(first)
    }
}

fn row_schema_bytes(schema: &RowSchema) -> Result<usize, CassieError> {
    schema.fields.iter().try_fold(
        add(
            size_of::<RowSchema>(),
            schema
                .fields
                .len()
                .checked_mul(size_of::<RowFieldMeta>())
                .ok_or_else(overflow)?,
        )?,
        |bytes, field| {
            let alias_bytes = field.aliases.iter().try_fold(
                field
                    .aliases
                    .len()
                    .checked_mul(size_of::<String>())
                    .ok_or_else(overflow)?,
                |bytes, alias| add(bytes, alias.len()),
            )?;
            add(
                bytes,
                add(
                    field.name.len(),
                    add(
                        field.normalized_name.len(),
                        add(alias_bytes, data_type_heap_bytes(&field.data_type)?)?,
                    )?,
                )?,
            )
        },
    )
}

fn data_type_heap_bytes(data_type: &DataType) -> Result<usize, CassieError> {
    match data_type {
        DataType::Array(inner) => add(size_of::<DataType>(), data_type_heap_bytes(inner)?),
        _ => Ok(0),
    }
}

fn check_controls(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

fn add(left: usize, right: usize) -> Result<usize, CassieError> {
    left.checked_add(right).ok_or_else(overflow)
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("controlled ordered-row accounting overflow".to_owned())
}
