//! Controlled Midge-to-typed transport. JSON decoding remains a storage boundary.
use super::{
    controlled_storage_error, conversion, field_data_type, projected_field_value,
    try_json_to_typed_value, Cassie, CassieSession, DataType, QueryError, RowDecode,
    SessionRowCursor, Value, DEFAULT_BATCH_SIZE,
};
use crate::executor::typed_batch::TypedBatch;
use crate::types::lanes::RawLanes;
use crate::types::row_identity::{is_identity_reference, is_row_identity_column};
use crate::types::ColumnName;
use cassie_executor::typed_read_policy::{row_lane_conversion, RowLaneConversion};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::controls::{QueryExecutionControls, TypedTransport};
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;

mod authoritative;
mod cached_filter;
#[cfg(any(test, feature = "replay-benchmark-observation"))]
mod finished;
mod lanes;
pub(crate) use authoritative::{PartitionBatches, PartitionedScan, Partitioning};

const DOCUMENT_BATCH_ROWS: usize = 256;

pub(crate) struct TypedScanStream<'a> {
    cassie: &'a Cassie,
    cursor: Option<SessionRowCursor>,
    authoritative: Option<authoritative::AuthoritativeSource>,
    encoded: Option<cassie_storage::adapter::EncodedSource>,
    encoded_position: usize,
    /// Each schema column's lane, matched once against a cursor's shared
    /// field names.
    lane_slots: Option<(std::sync::Arc<[String]>, Vec<usize>)>,
    cached_filter: Option<cached_filter::CachedFilter>,
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    finished: Option<finished::Scan>,
    schema: Vec<(ColumnName, DataType)>,
    controls: &'a QueryExecutionControls,
    _schema_memory: QueryMemoryReservation,
}

impl<'a> TypedScanStream<'a> {
    pub(crate) fn prepare_finished_input(&mut self) -> Option<(u32, u64, u32, u64)> {
        if !self.lanes_admitted() {
            return None;
        }
        self.cursor.as_mut()?.prepare_finished_input()
    }

    pub(crate) fn input_schema(&self) -> &[(ColumnName, DataType)] {
        &self.schema
    }

    pub(crate) fn finished_input_exhausted(&self) -> bool {
        self.lane_slots.is_some()
            && self
                .cursor
                .as_ref()
                .is_some_and(SessionRowCursor::finished_input_exhausted)
    }

    /// A proven heap dimension can retain only pages returned by the lane
    /// cursor. Report even one late fallback before the next read can reset
    /// the field-slot cache.
    pub(crate) fn next_dimension_page(&mut self) -> Result<(Option<TypedBatch>, bool), QueryError> {
        conversion::check_controls(self.controls)?;
        match self.next_lane_batch(DEFAULT_BATCH_SIZE)? {
            LaneRead::Batch(page) => Ok((Some(page), true)),
            LaneRead::Exhausted => Ok((None, self.finished_input_exhausted())),
            LaneRead::Declined => Ok((self.next_document_batch(DEFAULT_BATCH_SIZE)?, false)),
        }
    }

    /// Lets a column-table source skip segments that a conjunctive filter
    /// excludes. The caller still applies the filter to every row it receives.
    pub(crate) fn set_column_pruning(
        &mut self,
        filter: &cassie_storage::adapter::ColumnBatchScanFilter,
    ) {
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.set_column_pruning(&self.cassie.midge, filter);
        }
        if let Some(source) = self.authoritative.as_mut() {
            source.set_pruning(self.cassie, filter, self.controls);
        }
    }

    /// Chooses between a serial read and waves of up to `requested` workers
    /// over id-range partitions. `None` when the source is not an
    /// authoritative column table, whose other readers have no partitions.
    ///
    /// # Errors
    ///
    /// Returns storage, resource-limit and cancellation errors.
    pub(crate) fn partitioning(
        &mut self,
        requested: usize,
    ) -> Result<Option<Partitioning<'_>>, QueryError> {
        let Some(source) = self.authoritative.as_mut() else {
            return Ok(None);
        };
        source
            .partitioning(self.cassie, &self.schema, requested, self.controls)
            .map(Some)
    }

    #[cfg(test)]
    fn is_encoded(&self) -> bool {
        self.encoded.is_some()
    }
    pub(crate) fn open(
        cassie: &'a Cassie,
        session: Option<&CassieSession>,
        collection: &str,
        fields: &[String],
        controls: &'a QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        Self::open_with_traversal(
            cassie,
            session,
            collection,
            fields,
            cassie_storage::adapter::RowTraversal::CompleteSource,
            controls,
        )
    }

    pub(crate) fn open_with_traversal(
        cassie: &'a Cassie,
        session: Option<&CassieSession>,
        collection: &str,
        fields: &[String],
        traversal: cassie_storage::adapter::RowTraversal<'_>,
        controls: &'a QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        Self::open_with_policy(
            cassie, session, collection, fields, traversal, controls, false,
        )
    }

    /// Opens only a native authoritative column source. Declines before opening
    /// a row cursor when the column source is unavailable.
    pub(crate) fn open_authoritative(
        cassie: &'a Cassie,
        session: Option<&CassieSession>,
        collection: &str,
        fields: &[String],
        traversal: cassie_storage::adapter::RowTraversal<'_>,
        controls: &'a QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        Self::open_with_policy(
            cassie, session, collection, fields, traversal, controls, true,
        )
    }

    fn open_with_policy(
        cassie: &'a Cassie,
        session: Option<&CassieSession>,
        collection: &str,
        fields: &[String],
        traversal: cassie_storage::adapter::RowTraversal<'_>,
        controls: &'a QueryExecutionControls,
        authoritative_only: bool,
    ) -> Result<Option<Self>, QueryError> {
        conversion::check_controls(controls)?;
        let (catalog_schema, _catalog_memory) = cassie
            .catalog
            .clone_schema_with_controls(collection, controls)?;
        let Some(catalog_schema) = catalog_schema else {
            return Ok(None);
        };
        let Some((schema, memory)) = projected_schema(&catalog_schema, fields, controls)? else {
            return Ok(None);
        };
        // A column index is read in segments, not by row.
        if !authoritative_only
            && !matches!(traversal, cassie_storage::adapter::RowTraversal::Named(_))
            && !session.is_some_and(|session| session.has_collection_changes(collection))
            && fields
                .iter()
                .all(|field| !is_identity_reference(field, catalog_schema.declares_id()))
            && super::has_covering_column_index(cassie, collection, fields)
        {
            match cassie.midge.controlled_encoded_source(
                collection,
                fields,
                &controls.storage_request(),
            ) {
                Ok(cassie_storage::adapter::EncodedSourceDecision::Hit(source)) => {
                    cassie.runtime.record_column_batch_scan(&source.metrics);
                    cassie
                        .runtime
                        .record_statement_storage_access(controls, "data", false, true);
                    return Ok(Some(Self {
                        cassie,
                        cursor: None,
                        authoritative: None,
                        encoded: Some(source),
                        encoded_position: 0,
                        lane_slots: None,
                        cached_filter: None,
                        #[cfg(any(test, feature = "replay-benchmark-observation"))]
                        finished: None,
                        schema,
                        controls,
                        _schema_memory: memory,
                    }));
                }
                Ok(cassie_storage::adapter::EncodedSourceDecision::Fallback(reason)) => {
                    cassie.runtime.record_column_batch_fallback(reason.as_str());
                }
                Ok(cassie_storage::adapter::EncodedSourceDecision::TransportBudget) => {
                    return Ok(None);
                }
                Err(error) => return Err(controlled_storage_error(cassie, controls, error.into())),
            }
        }
        if let Some(source) = authoritative::open(
            cassie, session, collection, fields, &schema, traversal, controls,
        )? {
            return Ok(Some(Self {
                cassie,
                cursor: None,
                authoritative: Some(source),
                encoded: None,
                encoded_position: 0,
                lane_slots: None,
                cached_filter: None,
                #[cfg(any(test, feature = "replay-benchmark-observation"))]
                finished: None,
                schema,
                controls,
                _schema_memory: memory,
            }));
        }
        if authoritative_only {
            return Ok(None);
        }
        let Some(cursor) = cassie
            .open_session_row_cursor_with_traversal(
                session,
                collection,
                RowDecode::ProjectedHistorical(fields.to_vec()),
                traversal,
                controls,
            )
            .map_err(|error| controlled_storage_error(cassie, controls, error))?
        else {
            return Ok(None);
        };
        cassie.runtime.record_parallel_scan_fallback();
        Ok(Some(Self {
            cassie,
            cursor: Some(cursor),
            authoritative: None,
            encoded: None,
            encoded_position: 0,
            lane_slots: None,
            cached_filter: None,
            #[cfg(any(test, feature = "replay-benchmark-observation"))]
            finished: None,
            schema,
            controls,
            _schema_memory: memory,
        }))
    }

    #[cfg(test)]
    pub(crate) fn next_batch(&mut self) -> Result<Option<TypedBatch>, QueryError> {
        self.next_batch_bounded(DEFAULT_BATCH_SIZE)
    }

    pub(crate) fn next_batch_bounded(
        &mut self,
        max_rows: usize,
    ) -> Result<Option<TypedBatch>, QueryError> {
        conversion::check_controls(self.controls)?;
        if let Some(source) = &self.encoded {
            let Some(segment) = source.segments.get(self.encoded_position) else {
                return Ok(None);
            };
            let _memory = self.controls.reserve_query_memory(mul(
                self.schema.len(),
                size_of::<crate::executor::typed_batch::Column>(),
            )?)?;
            let mut columns = Vec::with_capacity(self.schema.len());
            let mut lanes = ProfileLanes::default();
            for (name, data_type) in &self.schema {
                let field = segment
                    .fields
                    .iter()
                    .find(|field| {
                        crate::sql::ColumnIdentifierPath::reference_matches_stored(
                            name,
                            field.get().name(),
                        )
                    })
                    .ok_or_else(|| {
                        QueryError::General("validated encoded field missing".to_owned())
                    })?;
                if field.get().boolean_values().is_some() {
                    lanes.boolean = lanes.boolean.saturating_add(segment.row_ids.len());
                } else if field.get().numeric_values().is_some() {
                    lanes.numeric = lanes.numeric.saturating_add(segment.row_ids.len());
                } else {
                    lanes.json = lanes.json.saturating_add(field.get().values().len());
                    lanes.values = lanes.values.saturating_add(field.get().values().len());
                }
                columns.push(crate::executor::typed_batch::Column::from_encoded(
                    self.controls,
                    data_type,
                    field,
                )?);
            }
            let batch = TypedBatch::from_views(
                self.controls,
                &self.schema,
                &columns,
                segment.row_ids.len(),
                None,
            )?;
            self.encoded_position += 1;
            self.controls
                .statement_work()
                .record_typed_transport(TypedTransport::Encoded);
            profile_batch("encoded", &batch, lanes);
            return Ok(Some(batch));
        }
        if let Some(source) = self.authoritative.as_mut() {
            return source.next_batch(self.cassie, &self.schema, max_rows, self.controls);
        }
        #[cfg(any(test, feature = "replay-benchmark-observation"))]
        if self.finished.is_some() && max_rows != 0 {
            return self.next_finished_batch(max_rows);
        }
        self.next_heap_batch(max_rows)
    }

    fn next_heap_batch(&mut self, max_rows: usize) -> Result<Option<TypedBatch>, QueryError> {
        match self.next_lane_batch(max_rows)? {
            LaneRead::Batch(batch) => return Ok(Some(batch)),
            LaneRead::Exhausted => return Ok(None),
            LaneRead::Declined => {}
        }
        self.next_document_batch(max_rows)
    }

    /// Each output column refers to exactly one selected stored field. The
    /// reference `"Num"` is not the stored name `"Num"`, which has the quotes in
    /// it. Pages of one cursor share their names, so the match is made once per
    /// cursor.
    fn lane_slots(&mut self, fields: &std::sync::Arc<[String]>) -> Result<Vec<usize>, QueryError> {
        if let Some((names, slots)) = &self.lane_slots {
            if std::sync::Arc::ptr_eq(names, fields) {
                return Ok(slots.clone());
            }
        }
        let _memory = self
            .controls
            .reserve_query_memory(mul(self.schema.len(), size_of::<usize>())?)?;
        let mut slots = Vec::with_capacity(self.schema.len());
        for (name, _) in &self.schema {
            let mut matches = fields.iter().enumerate().filter(|(_, field)| {
                crate::sql::ColumnIdentifierPath::reference_matches_stored(name, field)
            });
            let (Some((index, _)), None) = (matches.next(), matches.next()) else {
                return Err(QueryError::General(
                    "lane field does not match the scan schema".to_owned(),
                ));
            };
            slots.push(index);
        }
        self.lane_slots = Some((std::sync::Arc::clone(fields), slots.clone()));
        Ok(slots)
    }

    /// A declined read leaves the next row for the document batch.
    fn next_lane_batch(&mut self, max_rows: usize) -> Result<LaneRead, QueryError> {
        if !self.lanes_admitted() {
            return Ok(LaneRead::Declined);
        }
        let filter = self
            .cached_filter
            .as_ref()
            .map(|filter| (self.schema[filter.column].0.as_str(), filter.bounds.clone()));
        let limit = DOCUMENT_BATCH_ROWS.min(DEFAULT_BATCH_SIZE).min(max_rows);
        let Some(page) = self
            .cursor
            .as_mut()
            .expect("row source exists without encoded source")
            .try_next_lanes(&self.cassie.midge, limit, self.controls, filter)
            .map_err(|error| controlled_storage_error(self.cassie, self.controls, error))?
        else {
            return Ok(LaneRead::Declined);
        };
        if let Some(filter) = &mut self.cached_filter {
            filter.record_page(&page, limit);
        }
        if page.rows() == 0 {
            return Ok(LaneRead::Exhausted);
        }
        self.page_batch(page).map(LaneRead::Batch)
    }

    /// Whether every scanned column has a lane carrier.
    fn lanes_admitted(&self) -> bool {
        self.schema
            .iter()
            .all(|(name, data_type)| row_lane_conversion(name, data_type).is_some())
    }

    /// The rows named by `ids`, in that order, as one batch. `None` declines
    /// without moving the stream: the scan then reads the whole source.
    pub(crate) fn try_batch_for_ids(
        &mut self,
        ids: &[String],
    ) -> Result<Option<TypedBatch>, QueryError> {
        conversion::check_controls(self.controls)?;
        if self.encoded.is_some() || self.authoritative.is_some() || !self.lanes_admitted() {
            return Ok(None);
        }
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        let Some(page) = cursor
            .try_lanes_for_ids(&self.cassie.midge, ids, self.controls)
            .map_err(|error| controlled_storage_error(self.cassie, self.controls, error))?
        else {
            return Ok(None);
        };
        self.page_batch(page).map(Some)
    }

    fn page_batch(
        &mut self,
        mut page: cassie_storage::adapter::LanePage,
    ) -> Result<TypedBatch, QueryError> {
        let rows = page.rows();
        let slots = self.lane_slots(page.shared_fields())?;
        let mut lanes = page.take_lanes().into_iter().map(Some).collect::<Vec<_>>();
        let mut columns = Vec::with_capacity(self.schema.len());
        let mut profile = ProfileLanes::default();
        for ((name, data_type), &index) in self.schema.iter().zip(&slots) {
            let shared = slots.iter().filter(|&&slot| slot == index).count() > 1;
            let raw = if shared {
                lanes[index].clone()
            } else {
                lanes[index].take()
            }
            .ok_or_else(|| QueryError::General("lane reused".to_owned()))?;
            match raw {
                RawLanes::Bool { .. } => profile.boolean = profile.boolean.saturating_add(rows),
                RawLanes::I64 { .. } | RawLanes::F64 { .. } => {
                    profile.numeric = profile.numeric.saturating_add(rows);
                }
                _ => {}
            }
            columns.push(match row_lane_conversion(name, data_type) {
                Some(RowLaneConversion::Text) => {
                    profile.values = profile.values.saturating_add(rows);
                    lanes::text_column(self.controls, data_type, &raw)?
                }
                Some(RowLaneConversion::Native) => {
                    crate::executor::typed_batch::Column::from_lanes(self.controls, data_type, raw)?
                }
                None => {
                    return Err(QueryError::General(
                        "lane field has no typed row conversion".to_owned(),
                    ));
                }
            });
        }
        drop(lanes);
        drop(page);
        let batch = TypedBatch::from_views(self.controls, &self.schema, &columns, rows, None)?;
        self.cassie
            .runtime
            .record_statement_storage_access(self.controls, "data", false, true);
        self.controls
            .statement_work()
            .record_typed_transport(TypedTransport::HeapLane);
        profile_batch("lanes", &batch, profile);
        Ok(batch)
    }

    fn next_document_batch(&mut self, max_rows: usize) -> Result<Option<TypedBatch>, QueryError> {
        let documents = self
            .cursor
            .as_mut()
            .expect("row source exists without encoded source")
            .next_typed_documents(
                &self.cassie.midge,
                DOCUMENT_BATCH_ROWS.min(DEFAULT_BATCH_SIZE).min(max_rows),
                self.controls,
            )
            .map_err(|error| controlled_storage_error(self.cassie, self.controls, error))?;
        if documents.is_empty() {
            return Ok(None);
        }
        let bytes = mul(
            self.schema.len(),
            add(
                size_of::<Vec<Value>>(),
                mul(documents.len(), size_of::<Value>())?,
            )?,
        )?;
        let mut memory = self.controls.reserve_query_memory(bytes)?;
        let mut columns = Vec::with_capacity(self.schema.len());
        let mut lanes = ProfileLanes::default();
        for (name, data_type) in &self.schema {
            // Classify the same branch as the per-lane conversion below, once per column.
            if is_row_identity_column(name) {
                lanes.identity = lanes.identity.saturating_add(documents.len());
            } else {
                lanes.documents = lanes.documents.saturating_add(documents.len());
            }
            lanes.values = lanes.values.saturating_add(documents.len());
            // Admit the decoded carriers of the column in one step, while the
            // source guards remain live.
            let mut heap = 0;
            for source in &documents {
                conversion::check_controls(self.controls)?;
                heap = add(heap, column_value_bytes(source.document(), name)?)?;
            }
            memory.try_grow(heap)?;
            let mut values = Vec::with_capacity(documents.len());
            for source in &documents {
                conversion::check_controls(self.controls)?;
                let document = source.document();
                let mut value = if is_row_identity_column(name) {
                    Value::String(document.id.clone())
                } else {
                    document
                        .payload
                        .as_object()
                        .and_then(|object| projected_field_value(object, name))
                        .map_or(Ok(Value::Null), |value| {
                            try_json_to_typed_value(value, data_type)
                        })?
                };
                super::hydrate_character_array_value(
                    &mut value,
                    data_type,
                    self.controls,
                    &mut memory,
                )?;
                values.push(value);
            }
            columns.push(values);
        }
        let batch =
            TypedBatch::from_columns(self.controls, &self.schema, &columns, documents.len(), None)?;
        self.cassie
            .runtime
            .record_statement_storage_access(self.controls, "data", false, true);
        self.controls
            .statement_work()
            .record_typed_transport(TypedTransport::Document);
        profile_batch("documents", &batch, lanes);
        Ok(Some(batch))
    }
}

/// The outcome of one integer lane read.
enum LaneRead {
    /// The next row is outside the lane proof or the scan is not integer-only.
    Declined,
    /// The source has no more rows.
    Exhausted,
    Batch(TypedBatch),
}

#[derive(Clone, Copy, Default)]
struct ProfileLanes {
    documents: usize,
    identity: usize,
    values: usize,
    numeric: usize,
    boolean: usize,
    json: usize,
}

type ProjectedSchema = (Vec<(ColumnName, DataType)>, QueryMemoryReservation);

fn projected_schema(
    catalog_schema: &cassie_catalog::CollectionSchema,
    fields: &[String],
    controls: &QueryExecutionControls,
) -> Result<Option<ProjectedSchema>, QueryError> {
    let bytes = fields.iter().try_fold(512, |bytes, field| {
        add(
            bytes,
            add(mul(field.len(), 64)?, size_of::<(ColumnName, DataType)>())?,
        )
    })?;
    let mut memory = controls.reserve_query_memory(bytes)?;
    let mut schema = Vec::with_capacity(fields.len());
    for field in fields {
        let data_type = if is_identity_reference(field, catalog_schema.declares_id()) {
            DataType::Text
        } else {
            let Some(data_type) = field_data_type(Some(catalog_schema), field) else {
                return Ok(None);
            };
            memory.try_grow(data_type_clone_bytes(data_type)?)?;
            data_type.clone()
        };
        schema.push((field.into(), data_type));
    }
    Ok(Some((schema, memory)))
}

fn profile_batch(source: &'static str, batch: &TypedBatch, lanes: ProfileLanes) {
    // Completed-batch observations, not allocation counts or whole-query success.
    tracing::trace!(target: "cassie::typed_profile",
        event = "typed_transport_batch", source, rows = batch.len(), fields = batch.schema().len(),
        document_field_lanes = lanes.documents, document_identity_lanes = lanes.identity,
        value_carrier_slots = lanes.values,
        value_carrier_bytes = lanes.values.saturating_mul(size_of::<crate::types::Value>()),
        encoded_numeric_lanes = lanes.numeric, encoded_boolean_lanes = lanes.boolean,
        encoded_json_lanes = lanes.json,
    );
}

#[cfg(test)]
#[path = "typed/date_column_tests.rs"]
mod date_column_tests;

#[cfg(test)]
#[path = "typed/finished_tests.rs"]
mod finished_tests;

#[cfg(test)]
#[path = "typed/profile_tests.rs"]
mod profile_tests;

/// The heap bytes of one decoded column value of a document.
fn column_value_bytes(
    document: &cassie_storage::adapter::DocumentRef,
    column: &str,
) -> Result<usize, QueryError> {
    if is_row_identity_column(column) {
        return Ok(document.id.len());
    }
    let value = document
        .payload
        .as_object()
        .and_then(|object| projected_field_value(object, column));
    match value {
        None => Ok(0),
        Some(serde_json::Value::String(text)) => Ok(text.len()),
        Some(value) => Ok(cassie_runtime::accounted::json::retained_bytes(value)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FieldSchema, Schema};

    #[test]
    fn should_bound_heap_transport_by_typed_demand_before_converting_rows() {
        // Arrange
        let _guard = cassie_runtime::controls::scan_control::query_scan_control_test_guard();
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("memory fixture");
        cassie.startup().expect("bootstrap");
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE typed_demand (id TEXT PRIMARY KEY, n BIGINT) USING heap",
                vec![],
            )
            .expect("create");
        let values = (0..=256)
            .map(|row| format!("('{row:03}',{row})"))
            .collect::<Vec<_>>()
            .join(",");
        cassie
            .execute_sql(
                &session,
                &format!("INSERT INTO typed_demand VALUES {values}"),
                vec![],
            )
            .expect("seed");
        let controls = cassie.runtime.query_controls(std::time::Instant::now());
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "typed_demand",
            &["n".to_owned()],
            &controls,
        )
        .expect("open")
        .expect("typed");
        let visits = cassie.midge.query_scan_entries_for_diagnostics();
        let reads = cassie.runtime.snapshot().storage.data.reads;

        // Act
        let zero = stream.next_batch_bounded(0).expect("zero");
        let first = stream
            .next_batch_bounded(257)
            .expect("bounded")
            .expect("first");
        let first_visits = cassie.midge.query_scan_entries_for_diagnostics() - visits;
        let last = stream.next_batch_bounded(1).expect("single").expect("last");
        let end = stream.next_batch_bounded(256).expect("end");

        // Assert
        assert!(zero.is_none());
        assert_eq!(first_visits, 256);
        assert_eq!(first.len(), 256);
        for row in 0..first.len() {
            assert_eq!(
                first.value(0, row).expect("value"),
                Value::Int64(i64::try_from(row).expect("index"))
            );
        }
        assert_eq!(last.len(), 1);
        assert_eq!(last.value(0, 0).expect("tail"), Value::Int64(256));
        assert!(end.is_none());
        assert_eq!(
            cassie.midge.query_scan_entries_for_diagnostics() - visits,
            257
        );
        assert_eq!(cassie.runtime.snapshot().storage.data.reads - reads, 2);
        drop((first, last, stream));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_retain_validated_encoded_backing_after_advancing_the_scan() {
        // Arrange
        let _scan_control_guard =
            cassie_runtime::controls::scan_control::query_scan_control_test_guard();
        let path =
            std::env::temp_dir().join(format!("cassie-typed-encoded-{}", uuid::Uuid::new_v4()));
        let cassie = Cassie::new_with_data_dir(path.to_str().expect("path")).expect("Cassie");
        let session = cassie.create_session("tester", None);
        for sql in [
            "CREATE TABLE typed_encoded (n BIGINT)",
            "INSERT INTO typed_encoded (n) VALUES (9007199254740993), (NULL), (7)",
            "CREATE INDEX typed_encoded_idx ON typed_encoded USING column (n) WITH (segment_size = 1)",
        ] { cassie.execute_sql(&session, sql, vec![]).expect("setup"); }
        let controls = QueryExecutionControls::from_limits(
            &cassie.runtime.limits(),
            std::time::Instant::now(),
        );

        // Act
        let reads_before = cassie.runtime.snapshot().storage.data.reads;
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "typed_encoded",
            &["n".to_owned()],
            &controls,
        )
        .expect("open")
        .expect("typed stream");
        let encoded = stream.is_encoded();
        let object_lanes = stream
            .encoded
            .as_ref()
            .expect("encoded source")
            .segments
            .iter()
            .flat_map(|segment| &segment.fields)
            .map(|field| field.get().values().len())
            .sum::<usize>();
        let source_owner = std::sync::Arc::downgrade(
            &stream.encoded.as_ref().expect("encoded source").segments[0].fields[0],
        );
        let first = stream
            .next_batch()
            .expect("first read")
            .expect("first batch");
        let value = first.value(0, 0).expect("first value");
        let retained_slice = first.slice(&controls, 0, 1).expect("derived slice");
        drop(first);
        while stream.next_batch().expect("advance").is_some() {}
        drop(stream);

        // Assert
        assert!(encoded);
        assert_eq!(
            object_lanes, 0,
            "numeric encoded owners do not materialize JSON lanes"
        );
        assert!(
            cassie.runtime.snapshot().storage.data.reads > reads_before,
            "encoded reads remain observable"
        );
        assert!(
            source_owner.upgrade().is_some(),
            "derived view retains the encoded source lease"
        );
        assert_eq!(
            retained_slice.value(0, 0).expect("retained first value"),
            value
        );
        assert!(controls.current_query_memory_bytes() > 0);
        drop(retained_slice);
        assert!(
            source_owner.upgrade().is_none(),
            "final view releases the source lease"
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
        drop((session, cassie));
        std::fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn should_read_controlled_midge_documents_directly_into_typed_columns() {
        // Arrange
        let _scan_control_guard =
            cassie_runtime::controls::scan_control::query_scan_control_test_guard();
        let path = std::env::temp_dir().join(format!("cassie-typed-scan-{}", uuid::Uuid::new_v4()));
        let cassie = Cassie::new_with_data_dir(path.to_str().expect("path")).expect("cassie");
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "n".to_owned(),
                data_type: DataType::BigInt,
                nullable: true,
            }],
        };
        cassie
            .midge
            .create_collection("typed", schema.clone())
            .expect("collection");
        cassie.register_collection("typed", schema);
        cassie
            .midge
            .put_document(
                "typed",
                Some("a".to_owned()),
                serde_json::json!({"n": 9_007_199_254_740_993_i64}),
            )
            .expect("first");
        cassie
            .midge
            .put_document(
                "typed",
                Some("b".to_owned()),
                serde_json::json!({"n": null}),
            )
            .expect("second");
        let controls = QueryExecutionControls::from_limits(
            &cassie.runtime.limits(),
            std::time::Instant::now(),
        );

        // Act
        let mut stream =
            TypedScanStream::open(&cassie, None, "typed", &["n".to_owned()], &controls)
                .expect("open")
                .expect("typed path");
        let batch = stream.next_batch().expect("read").expect("batch");

        // Assert
        assert_eq!(batch.schema(), &[("n".into(), DataType::BigInt)]);
        assert_eq!(
            batch.value(0, 0).expect("exact integer"),
            Value::Int64(9_007_199_254_740_993)
        );
        assert_eq!(batch.value(0, 1).expect("SQL NULL"), Value::Null);
        assert!(stream.next_batch().expect("terminal read").is_none());
        drop((batch, stream));
        assert_eq!(controls.current_query_memory_bytes(), 0);
        drop(cassie);
        std::fs::remove_dir_all(path).expect("cleanup");
    }
}
