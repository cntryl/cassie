use std::collections::BTreeMap;

use bytes::Bytes;
use cntryl_midge::{MidgeResult, Query, ScanIterator};
use serde::Serialize;

use crate::catalog::{IndexKind, IndexMeta};

use super::key_encoding::{self, CapacityKeyKind, CapacityKeyPrefix};
use super::{
    CassieError, DataReadTransaction, Midge, StorageFamily, StorageRequestContext,
    DEFAULT_FAMILY_NAME,
};

const FAMILY_SCHEMA: &str = "schema";
const FAMILY_DATA: &str = "data";
const FAMILY_TEMP: &str = "temp";
const FAMILY_DEFAULT: &str = "default";

const CATEGORY_ROW_BLOBS: &str = "row_blobs";
const CATEGORY_SCALAR_INDEXES: &str = "scalar_indexes";
const CATEGORY_FULLTEXT: &str = "fulltext";
const CATEGORY_VECTOR_SIDECARS: &str = "vector_sidecars";
const CATEGORY_COLUMN_BATCHES: &str = "column_batches";
const CATEGORY_PROJECTION_METADATA: &str = "projection_metadata";
const CATEGORY_TEMP_ARTIFACTS: &str = "temp_artifacts";
const CATEGORY_OTHER: &str = "other";

const CATEGORY_NAMES: &[&str] = &[
    CATEGORY_ROW_BLOBS,
    CATEGORY_SCALAR_INDEXES,
    CATEGORY_FULLTEXT,
    CATEGORY_VECTOR_SIDECARS,
    CATEGORY_COLUMN_BATCHES,
    CATEGORY_PROJECTION_METADATA,
    CATEGORY_TEMP_ARTIFACTS,
    CATEGORY_OTHER,
];

#[derive(Debug, Clone, Serialize)]
pub struct CapacityReport {
    pub advisory: bool,
    pub local_only: bool,
    pub persisted_metadata: bool,
    pub entries: u64,
    pub key_bytes: u64,
    pub value_bytes: u64,
    pub total_bytes: u64,
    pub families: BTreeMap<String, CapacityBucket>,
    pub categories: BTreeMap<String, CapacityBucket>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapacityBucket {
    pub supported: bool,
    pub entries: u64,
    pub key_bytes: u64,
    pub value_bytes: u64,
    pub total_bytes: u64,
}

impl CapacityBucket {
    fn supported() -> Self {
        Self {
            supported: true,
            entries: 0,
            key_bytes: 0,
            value_bytes: 0,
            total_bytes: 0,
        }
    }

    fn record(&mut self, key_bytes: u64, value_bytes: u64) {
        self.entries = self.entries.saturating_add(1);
        self.key_bytes = self.key_bytes.saturating_add(key_bytes);
        self.value_bytes = self.value_bytes.saturating_add(value_bytes);
        self.total_bytes = self
            .total_bytes
            .saturating_add(key_bytes.saturating_add(value_bytes));
    }

    fn add(&mut self, contribution: &Self) {
        self.entries = self.entries.saturating_add(contribution.entries);
        self.key_bytes = self.key_bytes.saturating_add(contribution.key_bytes);
        self.value_bytes = self.value_bytes.saturating_add(contribution.value_bytes);
        self.total_bytes = self.total_bytes.saturating_add(contribution.total_bytes);
    }
}

impl CapacityReport {
    fn empty() -> Self {
        let families = [FAMILY_SCHEMA, FAMILY_DATA, FAMILY_TEMP, FAMILY_DEFAULT]
            .into_iter()
            .map(|family| (family.to_string(), CapacityBucket::supported()))
            .collect();
        let categories = CATEGORY_NAMES
            .iter()
            .map(|category| ((*category).to_string(), CapacityBucket::supported()))
            .collect();

        Self {
            advisory: true,
            local_only: true,
            persisted_metadata: false,
            entries: 0,
            key_bytes: 0,
            value_bytes: 0,
            total_bytes: 0,
            families,
            categories,
            errors: Vec::new(),
        }
    }

    fn record_family_error(&mut self, family: &str, error: &impl ToString) {
        self.families
            .entry(family.to_string())
            .or_insert_with(CapacityBucket::supported)
            .supported = false;
        self.errors.push(format!("{family}: {}", error.to_string()));
    }

    fn scan_family(
        &mut self,
        midge: &Midge,
        family: &CapacityFamily<'_>,
        prefixes: &[CapacityKeyPrefix],
        controls: Option<&StorageRequestContext<'_>>,
    ) {
        let tx = match family.begin_read(midge) {
            Ok(tx) => tx,
            Err(error) => {
                self.record_family_error(family.error_name(), &error);
                return;
            }
        };
        let scan = tx.scan(&Query::new().prefix(Bytes::new()));
        self.record_family_scan(family, scan, prefixes, controls);
    }

    fn record_family_scan(
        &mut self,
        family: &CapacityFamily<'_>,
        scan: MidgeResult<ScanIterator<'_>>,
        prefixes: &[CapacityKeyPrefix],
        controls: Option<&StorageRequestContext<'_>>,
    ) {
        let family_name = family.logical_name();
        // A lazy scan can fail after yielding entries. Publish the scope's
        // counters only once the iterator has reached the end successfully.
        let contribution = match scan
            .and_then(|scan| CapacityContribution::read(family_name, scan, prefixes, controls))
        {
            Ok(contribution) => contribution,
            Err(error) => {
                self.record_family_error(family.error_name(), &error);
                return;
            }
        };

        let total = &contribution.total;
        self.entries = self.entries.saturating_add(total.entries);
        self.key_bytes = self.key_bytes.saturating_add(total.key_bytes);
        self.value_bytes = self.value_bytes.saturating_add(total.value_bytes);
        self.total_bytes = self.total_bytes.saturating_add(total.total_bytes);
        self.families
            .get_mut(family_name)
            .expect("fixed capacity family")
            .add(total);
        if total.entries != 0 {
            if let CapacityFamily::Database(name) = family {
                self.families
                    .entry(format!("database:{name}"))
                    .or_insert_with(CapacityBucket::supported)
                    .add(total);
            }
        }
        for (category, bucket) in contribution.categories {
            self.categories
                .get_mut(category)
                .expect("fixed capacity category")
                .add(&bucket);
        }
    }
}

struct CapacityContribution {
    total: CapacityBucket,
    categories: BTreeMap<&'static str, CapacityBucket>,
}

impl CapacityContribution {
    fn read(
        family: &str,
        scan: ScanIterator<'_>,
        prefixes: &[CapacityKeyPrefix],
        controls: Option<&StorageRequestContext<'_>>,
    ) -> MidgeResult<Self> {
        let mut total = CapacityBucket::supported();
        let mut categories = BTreeMap::new();
        for entry in scan {
            // The caller checks again and discards the whole report.
            if controls.is_some_and(|controls| controls.check_interruption().is_err()) {
                break;
            }
            let (key, value) = entry?;
            let category = capacity_category_for_entry(family, &key, &value, prefixes);
            let key_bytes = usize_to_u64(key.len());
            let value_bytes = usize_to_u64(value.len());
            total.record(key_bytes, value_bytes);
            categories
                .entry(category)
                .or_insert_with(CapacityBucket::supported)
                .record(key_bytes, value_bytes);
        }
        Ok(Self { total, categories })
    }
}

impl Midge {
    /// The exact entries and bytes of all keys and values by family and category.
    /// This reads all of them. A family that cannot be read is listed under `errors`.
    ///
    /// # Errors
    /// Returns an error when `controls` interrupt the request.
    pub fn capacity_report(
        &self,
        controls: Option<&StorageRequestContext<'_>>,
    ) -> Result<CapacityReport, CassieError> {
        let interrupted = || controls.map_or(Ok(()), StorageRequestContext::check_interruption);
        let prefixes = key_encoding::capacity_key_prefixes();
        let mut report = CapacityReport::empty();

        for family in [
            CapacityFamily::Storage(FAMILY_SCHEMA, StorageFamily::Schema),
            CapacityFamily::Storage(FAMILY_TEMP, StorageFamily::Temp),
            CapacityFamily::Named(FAMILY_DEFAULT, DEFAULT_FAMILY_NAME),
        ] {
            report.scan_family(self, &family, &prefixes, controls);
            interrupted()?;
        }

        let databases = match self.list_databases() {
            Ok(databases) => databases,
            Err(error) => {
                report.record_family_error(FAMILY_DATA, &error);
                return Ok(report);
            }
        };
        for database in databases {
            let family = CapacityFamily::Database(&database.name);
            report.scan_family(self, &family, &prefixes, controls);
            interrupted()?;
        }

        Ok(report)
    }

    /// The bytes of all keys and values that `database` holds. The scan stops when
    /// `controls` interrupt the request.
    ///
    /// # Errors
    /// Returns an error for an unknown database, a failed read or an interrupted request.
    pub fn database_size(
        &self,
        database: &str,
        controls: Option<&StorageRequestContext<'_>>,
    ) -> Result<u64, CassieError> {
        let tx = self.begin_database_readonly_tx(database)?;
        let mut bytes = 0_u64;
        for entry in tx.scan(&Query::new().prefix(Bytes::new()))? {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            let (key, value) = entry?;
            bytes = bytes
                .saturating_add(usize_to_u64(key.len()))
                .saturating_add(usize_to_u64(value.len()));
        }
        Ok(bytes)
    }
}

enum CapacityFamily<'a> {
    Storage(&'a str, StorageFamily),
    Named(&'a str, &'a str),
    Database(&'a str),
}

impl<'a> CapacityFamily<'a> {
    fn logical_name(&self) -> &'a str {
        match self {
            Self::Storage(name, _) | Self::Named(name, _) => name,
            Self::Database(_) => FAMILY_DATA,
        }
    }

    fn error_name(&self) -> &'a str {
        match self {
            Self::Database(name) => name,
            _ => self.logical_name(),
        }
    }

    fn begin_read(&self, midge: &Midge) -> Result<DataReadTransaction, CassieError> {
        match self {
            Self::Storage(_, family) => midge.begin_family_readonly_tx(*family),
            Self::Named(_, family) => midge.begin_named_readonly_tx(family),
            Self::Database(name) => midge.begin_database_readonly_tx(name),
        }
    }
}

fn capacity_category_for_entry(
    family: &str,
    key: &[u8],
    value: &[u8],
    prefixes: &[CapacityKeyPrefix],
) -> &'static str {
    if family == FAMILY_TEMP {
        return CATEGORY_TEMP_ARTIFACTS;
    }

    match capacity_key_kind(key, prefixes) {
        CapacityKeyKind::RowBlob => CATEGORY_ROW_BLOBS,
        CapacityKeyKind::ScalarIndex => CATEGORY_SCALAR_INDEXES,
        CapacityKeyKind::FullTextMetadata => CATEGORY_FULLTEXT,
        CapacityKeyKind::IndexMetadata => index_metadata_category(value),
        CapacityKeyKind::VectorSidecar => CATEGORY_VECTOR_SIDECARS,
        CapacityKeyKind::ColumnBatch => CATEGORY_COLUMN_BATCHES,
        CapacityKeyKind::ProjectionMetadata => CATEGORY_PROJECTION_METADATA,
        CapacityKeyKind::TempArtifact => CATEGORY_TEMP_ARTIFACTS,
        CapacityKeyKind::Other => CATEGORY_OTHER,
    }
}

fn capacity_key_kind(key: &[u8], prefixes: &[CapacityKeyPrefix]) -> CapacityKeyKind {
    prefixes
        .iter()
        .find(|candidate| key.starts_with(&candidate.prefix))
        .map_or(CapacityKeyKind::Other, |candidate| candidate.kind)
}

fn index_metadata_category(value: &[u8]) -> &'static str {
    let Ok(index) = serde_json::from_slice::<IndexMeta>(value) else {
        return CATEGORY_OTHER;
    };

    match index.kind {
        IndexKind::Scalar | IndexKind::TimeSeries => CATEGORY_SCALAR_INDEXES,
        IndexKind::FullText | IndexKind::Hybrid => CATEGORY_FULLTEXT,
        IndexKind::Vector => CATEGORY_VECTOR_SIDECARS,
        IndexKind::Column => CATEGORY_COLUMN_BATCHES,
    }
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use cassie_core::types::{DataType, FieldSchema, Schema};
    use cntryl_midge::{Direction, MidgeError, TransactionMode};

    use super::*;

    fn counts(bucket: &CapacityBucket) -> [u64; 4] {
        [
            bucket.entries,
            bucket.key_bytes,
            bucket.value_bytes,
            bucket.total_bytes,
        ]
    }

    fn increase(before: Option<&CapacityBucket>, after: &CapacityBucket) -> [u64; 4] {
        let [entries, keys, values, bytes] = counts(after);
        let [old_entries, old_keys, old_values, old_bytes] = before.map_or([0; 4], counts);
        [
            entries - old_entries,
            keys - old_keys,
            values - old_values,
            bytes - old_bytes,
        ]
    }

    #[test]
    fn should_count_only_live_database_bytes_visible_to_the_statement() {
        use crate::adapter::request_test_support::TestRequest;
        use crate::adapter::{NativeStatementReadScope, NativeStatementSnapshot};
        use std::sync::Arc;

        // Arrange
        let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory fixture"));
        midge.create_database("peer", None).expect("peer database");
        midge
            .raw_put(StorageFamily::Data, b"ab", b"123")
            .expect("first value");
        midge
            .raw_put(StorageFamily::Schema, b"s", b"global")
            .expect("global value");
        let request = TestRequest::default();
        let snapshot =
            NativeStatementSnapshot::capture(&midge, "postgres", &request.context(), false)
                .expect("snapshot");
        midge
            .raw_put(StorageFamily::Data, b"ab", b"more bytes")
            .expect("replace value");

        // Act
        let before = {
            let _scope = NativeStatementReadScope::enter(Some(&snapshot), None);
            midge
                .database_size("postgres", None)
                .expect("statement size")
        };
        let after = midge.database_size("postgres", None).expect("current size");
        let peer = midge.database_size("peer", None).expect("peer size");

        // Assert
        assert_eq!(before, 5);
        assert_eq!(after, 12);
        assert_eq!(peer, 0);
    }

    /// Refs #2760.
    #[test]
    fn should_stop_the_capacity_report_when_the_request_is_canceled() {
        use crate::adapter::request_test_support::TestRequest;

        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory fixture");
        midge
            .raw_put(StorageFamily::Data, b"key", b"value")
            .expect("write a row");
        let request = TestRequest::default();
        let completed = midge.capacity_report(Some(&request.context()));
        request.cancel();

        // Act
        let canceled = midge.capacity_report(Some(&request.context()));

        // Assert
        assert!(completed.is_ok());
        assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    }

    /// Refs #2760.
    #[test]
    fn should_stop_inside_a_capacity_scan_when_the_request_is_canceled() {
        use crate::adapter::request_test_support::TestRequest;

        // Arrange
        let request = std::sync::Arc::new(TestRequest::default());
        let canceling = std::sync::Arc::clone(&request);
        let read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&read);
        let rows = (0..10).map(move |_| {
            if counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
                canceling.cancel();
            }
            Ok((Bytes::from_static(b"k"), Bytes::from_static(b"v")))
        });
        let prefixes = key_encoding::capacity_key_prefixes();

        // Act
        CapacityReport::empty().record_family_scan(
            &CapacityFamily::Database("canceled"),
            Ok(ScanIterator::from_iter(rows, Direction::Forward)),
            &prefixes,
            Some(&request.context()),
        );

        // Assert
        assert_eq!(read.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[test]
    fn should_count_each_physical_family_once_in_capacity_totals() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("memory fixture");
        midge.create_database("peer", None).expect("peer database");
        midge
            .create_database("empty", None)
            .expect("empty database");
        let before = midge.capacity_report(None).expect("capacity");

        for (family, key, value) in [
            (StorageFamily::Schema, b"s", b"sche".as_slice()),
            (StorageFamily::Temp, b"t", b"tmp".as_slice()),
            (StorageFamily::Data, b"p", b"seed".as_slice()),
        ] {
            midge
                .raw_put(family, key, value)
                .expect("write logical family");
        }
        let mut global = midge
            .default_tx(TransactionMode::ReadWrite)
            .expect("global writer");
        global
            .put(b"d".to_vec(), b"global".to_vec(), None)
            .expect("write global");
        global
            .commit(midge.write_options_buffered())
            .expect("commit global");
        let mut peer = midge
            .database_tx("peer", TransactionMode::ReadWrite)
            .expect("peer writer");
        let hash_key = key_encoding::row_hash_key("peer.public.items", "one");
        let hash_key_bytes = usize_to_u64(hash_key.len());
        peer.put(hash_key, b"hash".to_vec(), None)
            .expect("write peer");
        peer.commit(midge.write_options_buffered())
            .expect("commit peer");

        // Act
        let after = midge.capacity_report(None).expect("capacity");

        // Assert
        assert_eq!(before.errors, [] as [String; 0]);
        assert_eq!(after.errors, [] as [String; 0]);
        assert!(!after.families.contains_key("database:empty"));
        for (family, expected) in [
            (FAMILY_SCHEMA, [1, 1, 4, 5]),
            (FAMILY_TEMP, [1, 1, 3, 4]),
            (FAMILY_DEFAULT, [1, 1, 6, 7]),
            ("database:postgres", [1, 1, 4, 5]),
            ("database:peer", [1, hash_key_bytes, 4, 4 + hash_key_bytes]),
            (FAMILY_DATA, [2, 1 + hash_key_bytes, 8, 9 + hash_key_bytes]),
        ] {
            assert!(after.families[family].supported);
            assert_eq!(
                increase(before.families.get(family), &after.families[family]),
                expected
            );
        }
        for &category in CATEGORY_NAMES {
            let expected = match category {
                CATEGORY_PROJECTION_METADATA => [1, hash_key_bytes, 4, 4 + hash_key_bytes],
                CATEGORY_TEMP_ARTIFACTS => [1, 1, 3, 4],
                CATEGORY_OTHER => [3, 3, 14, 17],
                _ => [0; 4],
            };
            assert!(after.categories[category].supported);
            assert_eq!(
                increase(before.categories.get(category), &after.categories[category]),
                expected
            );
        }
        assert_eq!(after.entries - before.entries, 5);
        assert_eq!(after.key_bytes - before.key_bytes, 4 + hash_key_bytes);
        assert_eq!(after.value_bytes - before.value_bytes, 21);
        assert_eq!(after.total_bytes - before.total_bytes, 25 + hash_key_bytes);
    }

    #[test]
    fn should_discard_the_whole_scope_after_a_late_scan_error() {
        // Arrange
        let mut report = CapacityReport::empty();
        let prefixes = key_encoding::capacity_key_prefixes();
        let row = |key, value| Ok((Bytes::from_static(key), Bytes::from_static(value)));
        let error = MidgeError::Corruption("late block".to_string());
        let expected_error = format!("data: {error}");
        let failed = [
            Ok((
                Bytes::from(key_encoding::row_hash_key("data.public.items", "discard")),
                Bytes::from_static(b"partial"),
            )),
            Err(error),
        ];
        let scopes = [
            (
                "first",
                ScanIterator::from_iter(std::iter::once(row(b"k", b"v1")), Direction::Forward),
            ),
            (
                "data",
                ScanIterator::from_iter(failed.into_iter(), Direction::Forward),
            ),
            (
                "last",
                ScanIterator::from_iter(std::iter::once(row(b"kk", b"v2")), Direction::Forward),
            ),
        ];

        // Act
        for (name, scan) in scopes {
            report.record_family_scan(&CapacityFamily::Database(name), Ok(scan), &prefixes, None);
        }

        // Assert
        assert_eq!(report.errors, [expected_error]);
        assert!(!report.families[FAMILY_DATA].supported);
        assert_eq!(counts(&report.families[FAMILY_DATA]), [2, 3, 4, 7]);
        assert!(!report.families.contains_key("database:data"));
        assert_eq!(counts(&report.families["database:first"]), [1, 1, 2, 3]);
        assert_eq!(counts(&report.families["database:last"]), [1, 2, 2, 4]);
        assert_eq!(counts(&report.categories[CATEGORY_OTHER]), [2, 3, 4, 7]);
        assert_eq!(
            counts(&report.categories[CATEGORY_PROJECTION_METADATA]),
            [0; 4]
        );
        assert_eq!(
            [
                report.entries,
                report.key_bytes,
                report.value_bytes,
                report.total_bytes
            ],
            [2, 3, 4, 7]
        );
    }

    #[test]
    fn should_account_for_unique_reservations_as_scalar_index_bytes() {
        // Arrange
        let midge = Midge::new_in_memory("postgres").expect("open memory fixture");
        let collection = midge.canonical_collection_name("reserved");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "value".to_owned(),
                        data_type: DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .expect("create collection");
        midge
            .put_document(
                &collection,
                Some("row".to_owned()),
                serde_json::json!({"value": "example"}),
            )
            .expect("write row");
        let documents_only = midge.capacity_report(None).expect("capacity");
        let index = IndexMeta {
            definition_semantics_version: 0,
            collection: collection.clone(),
            name: "reserved_value".to_owned(),
            field: "value".to_owned(),
            fields: vec!["value".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: true,
            options: BTreeMap::new(),
        };
        midge
            .put_index(&index)
            .expect("publish unique scalar index");
        let reservation_prefix = crate::key_codec::encode_prefix(b"unique-reservation", &[]);
        let reservations = midge
            .raw_scan_prefix_database("postgres", &reservation_prefix)
            .expect("read materialized reservation");
        let [(key, owner)] = reservations.as_slice() else {
            panic!("expected exactly one reservation");
        };
        let reservation_bytes = usize_to_u64(key.len() + owner.len());
        let before = midge.capacity_report(None).expect("capacity");

        // Act
        midge
            .raw_delete(StorageFamily::Data, key)
            .expect("remove only the reservation");
        let after = midge.capacity_report(None).expect("capacity");

        // Assert
        assert_eq!(owner.as_slice(), b"row");
        assert_eq!(
            before.categories[CATEGORY_SCALAR_INDEXES].total_bytes,
            after.categories[CATEGORY_SCALAR_INDEXES].total_bytes + reservation_bytes
        );
        assert_eq!(
            before.categories[CATEGORY_OTHER].total_bytes,
            after.categories[CATEGORY_OTHER].total_bytes
        );
        assert!(after.categories[CATEGORY_SCALAR_INDEXES].total_bytes > 0);
        assert!(documents_only.categories[CATEGORY_ROW_BLOBS].total_bytes > 0);
        assert_eq!(
            after.categories[CATEGORY_ROW_BLOBS].total_bytes,
            documents_only.categories[CATEGORY_ROW_BLOBS].total_bytes
        );
        assert_eq!(before.total_bytes, after.total_bytes + reservation_bytes);
        for report in [&documents_only, &before, &after] {
            assert_eq!(report.errors, Vec::<String>::new());
            assert_eq!(
                report.total_bytes,
                report
                    .categories
                    .values()
                    .map(|bucket| bucket.total_bytes)
                    .sum::<u64>()
            );
        }
    }
}
