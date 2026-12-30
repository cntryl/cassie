use std::mem::size_of;
use std::sync::Arc;
use std::time::Duration;

use cassie_core::request::accounted::allocation::{grow_vec, try_reserve_vec};
use cassie_core::request::accounted::retained::{add, mul, serialized_json_bytes};
use cassie_core::request::accounted::{json, Accounted};
use cassie_core::request::{
    Interruption, RequestCancellation, RequestMemory, RequestMemoryReservation,
    DEFAULT_QUERY_MEMORY_BUDGET_BYTES,
};

use super::{
    key_encoding, payload_contains_index_membership, payload_contains_vector_membership,
    CassieError, CollectionCardinalityStats, CollectionMeta, IndexMeta, Midge,
    NativeStatementReadScope, NativeStatementSnapshot, Query, RowSchema, Schema,
    StorageRequestContext,
};
use crate::embeddings::VectorIndexRecord;

mod field;

use field::FieldAccumulator;

impl Midge {
    /// Collects advisory hints entirely from one ordinary native snapshot.
    /// Keeps the reservation with the result until the caller publishes it.
    ///
    /// # Errors
    /// Returns an error if the snapshot data cannot be read or admitted.
    #[doc(hidden)]
    pub fn collect_pinned_cardinality_stats(
        self: &Arc<Self>,
        snapshot: &Arc<NativeStatementSnapshot>,
        collection: &str,
        relation_id: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<Accounted<CollectionCardinalityStats>>, CassieError> {
        let database = crate::catalog::relation_database_name(collection)
            .unwrap_or_else(|| self.default_database.clone());
        if !snapshot.matches(self, &database) {
            return Ok(None);
        }
        let _pinned = NativeStatementReadScope::enter(Some(snapshot), None);
        let Some(source) = self
            .statement_projection_source_generation(collection)?
            .filter(|source| source.relation_id == relation_id)
        else {
            return Ok(None);
        };
        let admission = controls.reserve_query_memory(0)?;
        let (stats, memory) =
            self.collect_cardinality_stats(collection, source.generation, controls, &admission)?;
        Ok(Some(Accounted::from_admitted(stats, memory)))
    }

    /// Checks the current relation and generation together, under the caller's
    /// short catalog and collection guards, with no retained statement scope.
    ///
    /// # Errors
    /// Returns an error if current collection metadata cannot be read.
    #[doc(hidden)]
    pub fn cardinality_source_matches(
        &self,
        database: &str,
        collection: &str,
        relation_id: u64,
        generation: u64,
    ) -> Result<bool, CassieError> {
        let tx = self.begin_raw_database_adapter_tx(database, super::TransactionMode::ReadOnly)?;
        Ok(Self::load_row_schema_from_tx(&tx, collection)?
            .is_some_and(|schema| schema.relation_id == relation_id)
            && Self::load_collection_generation_from_tx(&tx, collection)? == generation)
    }

    /// Rebuilds exact planner hints under the default standalone memory allowance.
    /// # Errors
    /// Returns an error when a rebuild cannot be admitted, read, or published.
    pub fn rebuild_cardinality_stats_for_collection(
        &self,
        collection: &str,
    ) -> Result<CollectionCardinalityStats, CassieError> {
        let cancellation = RequestCancellation::new();
        let memory = RequestMemory::new(DEFAULT_QUERY_MEMORY_BUDGET_BYTES);
        let controls =
            StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
        self.rebuild_cardinality_stats_with_controls(collection, &controls)
            .map(|stats| stats.into_parts().0)
    }

    /// Rebuilds exact planner hints at the observed collection generation. The
    /// returned result keeps its reservation until the caller publishes it.
    /// # Errors
    /// Returns an error when a rebuild cannot be admitted, read, or published.
    #[doc(hidden)]
    pub fn rebuild_cardinality_stats_with_controls(
        &self,
        collection: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Accounted<CollectionCardinalityStats>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        // Maintenance reads the acknowledged row state, even when a caller is
        // still running with a pre-commit statement snapshot.
        let _fresh_reads = NativeStatementReadScope::enter(None, None);
        let gate = self.collection_write_gate(&collection);
        let _write_guard = loop {
            controls.check_interruption()?;
            if let Some(guard) = gate.try_lock_for(Duration::from_millis(2)) {
                break guard;
            }
        };

        let generation = self.collection_generation(&collection)?;
        let admission = controls.reserve_query_memory(0)?;
        let (stats, stats_memory) =
            self.collect_cardinality_stats(&collection, generation, controls, &admission)?;
        let stats = Accounted::from_admitted(stats, stats_memory);
        let (_encoding_memory, encoding) = serialize(stats.get(), &admission)?;
        let key_bytes = add(collection.len(), 32)?;
        // AdapterTransaction::put retains independent copies of the key and
        // encoding until native commit takes ownership of the metadata.
        let _publication_memory =
            admission.try_sibling(add(encoding.len(), mul(key_bytes, 2)?)?)?;
        controls.check_interruption()?;
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        tx.put(Self::cardinality_key(&collection), encoding, None)
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(stats)
    }

    fn collect_cardinality_stats(
        &self,
        collection: &str,
        generation: u64,
        controls: &StorageRequestContext<'_>,
        admission: &RequestMemoryReservation,
    ) -> Result<(CollectionCardinalityStats, RequestMemoryReservation), CassieError> {
        let (schema, column_store) = self.cardinality_source_descriptor(collection, controls)?;
        let active_fields = schema.get().fields.iter().filter(|field| !field.retired);
        let (fields, field_directory) = try_reserve_vec(active_fields.clone().count(), admission)?;
        let _field_directory = field_directory;
        let mut fields = fields;
        for field in active_fields {
            fields.push(FieldAccumulator::new(&field.name, admission)?);
        }

        let (indexes, index_directory) =
            self.cardinality_membership_sources(collection, controls, admission)?;
        let _index_directory = index_directory;
        let mut indexes = indexes;
        let row_count = self.scan_complete_rows_with_schema(
            collection,
            schema,
            column_store,
            controls,
            |document| {
                for field in &mut fields {
                    field.observe(&document.payload)?;
                }
                for index in &mut indexes {
                    index.observe(&document.payload);
                }
                Ok::<_, CassieError>(true)
            },
        )?;

        let mut stats_memory = admission.try_sibling(0)?;
        let mut stats = CollectionCardinalityStats {
            built_generation: generation,
            row_count: row_count as u64,
            hydrated: true,
            ..CollectionCardinalityStats::default()
        };
        for field in fields {
            controls.check_interruption()?;
            let (name, field_stats) = field.finish(&mut stats_memory)?;
            stats.set_field_stats(name, field_stats);
        }
        for index in indexes {
            index.publish(&mut stats, &mut stats_memory)?;
        }
        Ok((stats, stats_memory))
    }

    fn cardinality_source_descriptor(
        &self,
        collection: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(Accounted<RowSchema>, bool), CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let column_store = if let Some(raw) = tx
            .get(&key_encoding::collection_metadata_key(collection))
            .map_err(CassieError::from)?
        {
            let _memory = controls.reserve_query_memory(json::decoded_text_bytes(&raw)?)?;
            let metadata: CollectionMeta = serde_json::from_slice(&raw).map_err(|error| {
                CassieError::Parse(format!("invalid collection metadata: {error}"))
            })?;
            metadata.storage_mode.uses_column_store_storage()
        } else {
            false
        };

        if let Some(raw) = tx
            .get(&Self::row_schema_key(collection))
            .map_err(CassieError::from)?
        {
            let memory = controls.reserve_query_memory(json::decoded_text_bytes(&raw)?)?;
            // The existing reader normalizes persisted legacy field names.
            let schema = Self::load_row_schema_from_tx(&tx, collection)?
                .ok_or_else(|| CassieError::CollectionNotFound(collection.to_owned()))?;
            return Ok((Accounted::from_admitted(schema, memory), column_store));
        }

        let raw = tx
            .get(&Self::collection_schema_key(collection))
            .map_err(CassieError::from)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_owned()))?;
        let memory = controls.reserve_query_memory(json::decoded_text_bytes(&raw)?)?;
        let schema: Schema = serde_json::from_slice(&raw).map_err(|error| {
            CassieError::Parse(format!("invalid schema for '{collection}': {error}"))
        })?;
        // The legacy conversion clones fields into the row descriptor. The
        // JSON allowance covers both the source descriptor and its conversion.
        Ok((
            Accounted::from_admitted(RowSchema::from_schema(&schema), memory),
            column_store,
        ))
    }

    fn cardinality_membership_sources(
        &self,
        collection: &str,
        controls: &StorageRequestContext<'_>,
        admission: &RequestMemoryReservation,
    ) -> Result<(Vec<IndexAccumulator>, RequestMemoryReservation), CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let mut directory = admission.try_sibling(0)?;
        let mut entries = Vec::new();
        for (prefix, decode, box_bytes) in [
            (
                Self::index_collection_prefix(collection),
                IndexSource::decode_index as DecodeIndexSource,
                0,
            ),
            (
                Self::vector_index_collection_prefix(collection),
                |raw| Ok(serde_json::from_slice(raw).ok().map(IndexSource::Vector)),
                size_of::<VectorIndexRecord>(),
            ),
        ] {
            let scan = tx
                .scan(&Query::new().prefix(prefix.into()))
                .map_err(CassieError::from)?;
            for entry in scan {
                controls.check_interruption()?;
                let (_, raw) = entry.map_err(CassieError::from)?;
                let lease = admission.try_sibling(add(
                    add(raw.len(), json::decoded_text_bytes(&raw)?)?,
                    box_bytes,
                )?)?;
                let Some(source) = decode(&raw)? else {
                    continue;
                };
                if source.collection() == collection {
                    grow_vec(&mut entries, 1, &mut directory)?;
                    entries.push(IndexAccumulator {
                        source: Accounted::from_admitted(source, lease),
                        count: 0,
                    });
                }
            }
        }
        Ok((entries, directory))
    }
}

type DecodeIndexSource = fn(&[u8]) -> Result<Option<IndexSource>, CassieError>;

enum IndexSource {
    Index(IndexMeta),
    Vector(Box<VectorIndexRecord>),
}

impl IndexSource {
    fn decode_index(raw: &[u8]) -> Result<Option<Self>, CassieError> {
        Midge::decode_index_definition(raw).map(|entry| entry.map(Self::Index))
    }

    fn collection(&self) -> &str {
        match self {
            Self::Index(index) => &index.collection,
            Self::Vector(record) => &record.collection,
        }
    }
}

struct IndexAccumulator {
    source: Accounted<IndexSource>,
    count: u64,
}

impl IndexAccumulator {
    fn observe(&mut self, payload: &serde_json::Value) {
        let matches = match self.source.get() {
            IndexSource::Index(index) => payload_contains_index_membership(payload, index),
            IndexSource::Vector(record) => payload_contains_vector_membership(payload, record),
        };
        self.count += u64::from(matches);
    }

    fn publish(
        self,
        stats: &mut CollectionCardinalityStats,
        stats_memory: &mut RequestMemoryReservation,
    ) -> Result<(), CassieError> {
        use cassie_core::catalog::storage_metadata::IndexCardinalityStats;
        let name = match self.source.get() {
            IndexSource::Index(index) => &index.name,
            IndexSource::Vector(record) => &record.field,
        };
        // The longest kind prefix is "time_series:"; formatted strings can
        // retain spare allocation beyond the prefix and name lengths.
        stats_memory.try_grow(add(
            map_entry_bytes::<IndexCardinalityStats>(),
            mul(add(name.len(), 16)?, 2)?,
        )?)?;
        let key = match self.source.get() {
            IndexSource::Index(index) => {
                CollectionCardinalityStats::index_key(&index.kind, &index.name)
            }
            IndexSource::Vector(record) => {
                CollectionCardinalityStats::vector_index_key(&record.field)
            }
        };
        stats.set_index_cardinality(key, self.count);
        Ok(())
    }
}

fn serialize<T: serde::Serialize + ?Sized>(
    value: &T,
    admission: &RequestMemoryReservation,
) -> Result<(RequestMemoryReservation, Vec<u8>), CassieError> {
    let bytes = serialized_json_bytes(value)?;
    let (buffer, memory) = try_reserve_vec(bytes, admission)?;
    let mut buffer = buffer;
    buffer.resize(bytes, 0);
    serde_json::to_writer(buffer.as_mut_slice(), value)?;
    Ok((memory, buffer))
}

// Reserve one complete BTree node per inserted entry, including internal-node
// edges. This covers sparse leaf splits even when all the other slots are free.
const fn map_entry_bytes<T>() -> usize {
    11 * (size_of::<String>() + size_of::<T>()) + 16 * size_of::<usize>()
}

#[cfg(test)]
mod tests {
    use cassie_core::types::{DataType, FieldSchema, Schema};

    use crate::adapter::Midge;

    #[test]
    fn should_rebuild_cardinality_using_only_the_selected_collection_index_definitions() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        midge
            .create_database("peer", None)
            .expect("create peer database");
        let target = "postgres.public.target_stats";
        let peer = "peer.public.peer_stats";
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "value".to_owned(),
                data_type: DataType::Int,
                nullable: false,
            }],
        };
        for collection in [target, peer] {
            midge
                .create_collection(collection, schema.clone())
                .expect("create collection");
        }
        midge
            .put_document(
                target,
                Some("1".to_owned()),
                serde_json::json!({"value": 1}),
            )
            .expect("write member row");
        let make_index = |collection: &str, name: &str, version| crate::catalog::IndexMeta {
            definition_semantics_version: version,
            collection: collection.to_owned(),
            name: name.to_owned(),
            field: "value".to_owned(),
            fields: vec!["value".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: crate::catalog::IndexKind::Scalar,
            unique: false,
            options: std::collections::BTreeMap::new(),
        };
        midge
            .put_index(&make_index(target, "target_idx", 0))
            .expect("publish target index");
        let unsupported = make_index(peer, "peer_idx", u32::MAX);
        let mut peer_tx = midge.begin_data_rw_tx_for(peer).expect("open peer storage");
        peer_tx
            .put(
                Midge::index_key(peer, "peer_idx"),
                serde_json::to_vec(&unsupported).expect("encode unsupported definition"),
                None,
            )
            .expect("seed unsupported index definition");
        peer_tx
            .commit(midge.write_options_buffered())
            .expect("commit peer definition");

        // Act
        let target_stats = midge.rebuild_cardinality_stats_for_collection(target);
        let peer_stats = midge.rebuild_cardinality_stats_for_collection(peer);

        // Assert
        let target_stats = target_stats.expect("unrelated index is not read");
        let index = crate::catalog::CollectionCardinalityStats::index_key(
            &crate::catalog::IndexKind::Scalar,
            "target_idx",
        );
        assert_eq!(target_stats.index_cardinality(&index), Some(1));
        assert!(
            peer_stats.is_err(),
            "the selected index definition still validates"
        );
    }

    #[test]
    fn should_order_rebuilt_integer_histograms_by_exact_value() {
        type Fixture<'a> = (&'a str, DataType, &'a [i64], &'a [(&'a str, u64)]);

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let samples: [Fixture<'_>; 2] = [
            ("numbers", DataType::Int, &[2, 10], &[("2", 1), ("10", 1)]),
            (
                "wide_numbers",
                DataType::BigInt,
                &[
                    9_007_199_254_740_993,
                    -2,
                    10,
                    -10,
                    9_007_199_254_740_992,
                    10,
                ],
                &[
                    ("-10", 1),
                    ("-2", 1),
                    ("10", 2),
                    ("9007199254740992", 1),
                    ("9007199254740993", 1),
                ],
            ),
        ];
        for (collection, data_type, values, expected) in samples {
            midge
                .create_collection(
                    collection,
                    Schema {
                        fields: vec![FieldSchema {
                            name: "value".to_owned(),
                            data_type,
                            nullable: false,
                        }],
                    },
                )
                .expect("create typed collection");
            for (offset, value) in values.iter().enumerate() {
                midge
                    .put_document(
                        collection,
                        Some(offset.to_string()),
                        serde_json::json!({"value": value}),
                    )
                    .expect("write integer row");
            }

            // Act
            let stats = midge
                .rebuild_cardinality_stats_for_collection(collection)
                .expect("rebuild persisted field stats");

            // Assert
            let field = &stats.fields["value"];
            assert_eq!(
                field.min_value.as_deref(),
                expected.first().map(|item| item.0)
            );
            assert_eq!(
                field.max_value.as_deref(),
                expected.last().map(|item| item.0)
            );
            assert_eq!(field.distinct_count, u64::try_from(expected.len()).unwrap());
            assert_eq!(field.histogram_buckets.len(), expected.len());
            for (bucket, (value, count)) in field.histogram_buckets.iter().zip(expected) {
                assert_eq!(
                    (bucket.lower.as_str(), bucket.upper.as_str(), bucket.count),
                    (*value, *value, *count)
                );
            }
        }
    }
    #[test]
    fn should_admit_the_cardinality_rebuild_peak_before_publishing_statistics() {
        use crate::adapter::{request_test_support::TestRequest, CassieError};

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let collection = "bounded_distinct_values";
        midge
            .create_collection(
                collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: DataType::Text,
                        nullable: true,
                    }],
                },
            )
            .unwrap();
        // Rows too wide to read ahead leave only the bytes the rebuild needs.
        let wide = "x".repeat(crate::adapter::scan_read_ahead::MAX_BYTES);
        for row in 0..8 {
            midge
                .put_document(
                    collection,
                    Some(row.to_string()),
                    serde_json::json!({"value": format!("{row}{wide}")}),
                )
                .unwrap();
        }
        let sizing = TestRequest::default();
        let expected = midge
            .rebuild_cardinality_stats_with_controls(collection, &sizing.context())
            .unwrap()
            .into_parts()
            .0;
        let peak = sizing.peak_query_memory_bytes();
        midge.delete_cardinality_stats(collection).unwrap();
        let refused = TestRequest::with_budget(peak - 1);
        let fitting = TestRequest::with_budget(peak);

        // Act
        let overage = midge.rebuild_cardinality_stats_with_controls(collection, &refused.context());
        let hint_after_refusal = midge.get_cardinality_stats(collection).unwrap();
        let rebuilt = midge
            .rebuild_cardinality_stats_with_controls(collection, &fitting.context())
            .unwrap();

        // Assert
        assert!(matches!(overage, Err(CassieError::ResourceLimit(_))));
        assert!(hint_after_refusal.is_none());
        assert_eq!(refused.current_query_memory_bytes(), 0);
        assert!(fitting.current_query_memory_bytes() > 0);
        assert_eq!(rebuilt.get(), &expected);
        let field = rebuilt.get().field_stats("value").unwrap();
        assert_eq!(field.distinct_count, 8);
        assert_eq!(field.histogram_buckets.len(), 8);
        assert_eq!(field.heavy_hitters.len(), 8);
        drop(rebuilt);
        assert_eq!(fitting.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_admit_the_durable_cardinality_schema_before_decoding_it() {
        use crate::adapter::{request_test_support::TestRequest, CassieError};

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let collection = "postgres.public.cardinality_descriptor";
        midge
            .create_collection(
                collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "field".repeat(24),
                        data_type: DataType::Text,
                        nullable: true,
                    }],
                },
            )
            .unwrap();
        let sizing = TestRequest::default();
        let (schema, _) = midge
            .cardinality_source_descriptor(collection, &sizing.context())
            .unwrap();
        let decode_peak = sizing.peak_query_memory_bytes();
        let refused = TestRequest::with_budget(decode_peak - 1);

        // Act
        let result = midge.cardinality_source_descriptor(collection, &refused.context());

        // Assert
        assert_eq!(schema.get().fields.len(), 1);
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
        assert_eq!(refused.current_query_memory_bytes(), 0);
    }
}
