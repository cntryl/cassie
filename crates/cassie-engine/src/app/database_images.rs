use std::collections::VecDeque;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Cassie;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{
    NativeStatementReadScope, NativeStatementSnapshot, QueryStorageRequest, StagedDatabaseFamily,
};

mod restore_publication;
mod staged_writes;

/// Legacy image version emitted for a v1 storage layout.
pub const DATABASE_IMAGE_VERSION: u16 = 1;
/// Image version with a checksummed header, emitted for a v2 storage layout.
pub const DATABASE_IMAGE_VERSION_WITH_PROTECTED_HEADER: u16 = 2;
const V1_LAYOUT_VERSION: &str = "cassie-midge-layout-v1-0.1.0";
const V1_INTEGRITY: &str = "sha256(catalog-and-data-frame-payloads)";
const V2_INTEGRITY: &str = "sha256(header-and-catalog-and-data-frame-payloads)";
const DATABASE_IMAGE_MAGIC: &[u8] = b"CASSIEDB";
const FRAME_HEADER: u8 = b'H';
const FRAME_CATALOG: u8 = b'C';
const FRAME_DATA: u8 = b'D';
const FRAME_FOOTER: u8 = b'F';
const IMAGE_CHUNK_BYTES: usize = 64 * 1024;
const MAX_IMAGE_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_CATALOG_BYTES: usize = 256 * 1024 * 1024;
const IMAGE_SCAN_PAGE_ENTRIES: usize = 256;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DatabaseImageHeader {
    image_version: u16,
    source_database: String,
    source_physical_family: String,
    schema_epoch: u64,
    data_epoch: u64,
    storage_layout_version: String,
    integrity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DatabaseImageFooter {
    catalog_entries: u64,
    data_entries: u64,
    checksum_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackupPhase {
    Header,
    Catalog,
    Data,
    Footer,
    Finished,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestorePhase {
    Magic,
    Header,
    Catalog,
    Data,
    Footer,
    /// A frame was refused or its data could not be written. Only `abort` is left.
    Failed,
    Closed,
}

/// A bounded-chunk logical backup stream. Database catalog records are framed
/// separately for rewrite on restore; data-family records are copied raw.
pub struct DatabaseBackupStream {
    cassie: Cassie,
    cancellation: QueryCancellationHandle,
    snapshot: Option<Arc<NativeStatementSnapshot>>,
    source_database: String,
    source_physical_family: String,
    schema_epoch: u64,
    data_epoch: u64,
    storage_layout_version: &'static str,
    catalog_entries: Vec<(Vec<u8>, Vec<u8>)>,
    /// The system-owned `cassie_graph` objects are rebuilt by the target
    /// database's own bootstrap, never carried in an image.
    skip_reserved: bool,
    catalog_index: usize,
    data_cursor: Option<Vec<u8>>,
    data_page: VecDeque<(Vec<u8>, Vec<u8>)>,
    data_exhausted: bool,
    pending: VecDeque<u8>,
    phase: BackupPhase,
    hasher: Sha256,
    catalog_count: u64,
    data_count: u64,
}

impl DatabaseBackupStream {
    /// Return the next length-delimited image chunk, or `None` at EOF.
    ///
    /// # Errors
    ///
    /// Returns an error if a frame cannot be encoded or the backup is canceled.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CassieError> {
        if matches!(self.phase, BackupPhase::Failed) {
            return Err(CassieError::Storage(
                "database backup source changed; begin a new backup".to_string(),
            ));
        }
        if matches!(self.phase, BackupPhase::Finished) && self.pending.is_empty() {
            return Ok(None);
        }
        if !matches!(self.phase, BackupPhase::Finished) {
            self.ensure_source_unchanged()?;
        }

        while self.pending.len() < IMAGE_CHUNK_BYTES {
            self.check_canceled()?;
            match self.phase {
                BackupPhase::Header => self.enqueue_header()?,
                BackupPhase::Catalog => {
                    if let Some((key, value)) = self.catalog_entries.get(self.catalog_index) {
                        let frame = encode_entry_frame(key, value)?;
                        self.hasher
                            .update(frame_integrity_bytes(FRAME_CATALOG, key, value));
                        self.catalog_count = self.catalog_count.saturating_add(1);
                        self.catalog_index += 1;
                        self.enqueue_frame(FRAME_CATALOG, &frame);
                    } else {
                        self.phase = BackupPhase::Data;
                    }
                }
                BackupPhase::Data => {
                    if self.data_page.is_empty() && !self.data_exhausted {
                        let _read = NativeStatementReadScope::enter(self.snapshot.as_ref(), None);
                        let page = self.cassie.midge.raw_scan_database_page(
                            &self.source_database,
                            b"",
                            self.data_cursor.as_deref(),
                            IMAGE_SCAN_PAGE_ENTRIES,
                        )?;
                        if page.is_empty() {
                            self.data_exhausted = true;
                        } else {
                            self.data_cursor = page.last().map(|(key, _)| key.clone());
                            let skip_reserved = self.skip_reserved;
                            self.data_page.extend(page.into_iter().filter(|(key, value)| {
                                let reserved = skip_reserved
                                    && cassie_storage::adapter::graph_catalog_entries::is_reserved_entry(
                                        key, value,
                                    );
                                !reserved && !cassie_storage::adapter::is_database_catalog_entry(key)
                            }));
                        }
                    }

                    if let Some((key, value)) = self.data_page.pop_front() {
                        let frame = encode_entry_frame(&key, &value)?;
                        self.hasher.update(frame_integrity_bytes(
                            FRAME_DATA,
                            key.as_slice(),
                            value.as_slice(),
                        ));
                        self.data_count = self.data_count.saturating_add(1);
                        self.enqueue_frame(FRAME_DATA, &frame);
                    } else if self.data_exhausted {
                        self.phase = BackupPhase::Footer;
                    }
                }
                BackupPhase::Footer => {
                    self.ensure_source_unchanged()?;
                    let footer = DatabaseImageFooter {
                        catalog_entries: self.catalog_count,
                        data_entries: self.data_count,
                        checksum_sha256: hex_digest(&self.hasher),
                    };
                    self.enqueue_frame(
                        FRAME_FOOTER,
                        &serde_json::to_vec(&footer).map_err(|error| {
                            CassieError::Parse(format!("encode database image footer: {error}"))
                        })?,
                    );
                    self.phase = BackupPhase::Finished;
                    self.snapshot = None;
                }
                BackupPhase::Finished | BackupPhase::Failed => break,
            }
        }

        if self.pending.is_empty() {
            return Ok(None);
        }
        self.check_canceled()?;
        let length = self.pending.len().min(IMAGE_CHUNK_BYTES);
        Ok(Some(self.pending.drain(..length).collect()))
    }

    fn check_canceled(&self) -> Result<(), CassieError> {
        if self.cancellation.is_canceled() {
            return Err(CassieError::QueryCanceled);
        }
        Ok(())
    }

    fn enqueue_header(&mut self) -> Result<(), CassieError> {
        self.pending.extend(DATABASE_IMAGE_MAGIC.iter().copied());
        let protected = self.storage_layout_version != V1_LAYOUT_VERSION;
        let header = DatabaseImageHeader {
            image_version: if protected {
                DATABASE_IMAGE_VERSION_WITH_PROTECTED_HEADER
            } else {
                DATABASE_IMAGE_VERSION
            },
            source_database: self.source_database.clone(),
            source_physical_family: self.source_physical_family.clone(),
            storage_layout_version: self.storage_layout_version.to_string(),
            schema_epoch: self.schema_epoch,
            data_epoch: self.data_epoch,
            integrity: if protected {
                V2_INTEGRITY
            } else {
                V1_INTEGRITY
            }
            .to_string(),
        };
        let payload = serde_json::to_vec(&header).map_err(|error| {
            CassieError::Parse(format!("encode database image header: {error}"))
        })?;
        if protected {
            self.hasher.update([FRAME_HEADER]);
            self.hasher.update(&payload);
        }
        self.enqueue_frame(FRAME_HEADER, &payload);
        self.phase = BackupPhase::Catalog;
        Ok(())
    }

    fn ensure_source_unchanged(&mut self) -> Result<(), CassieError> {
        if self.source_family_matches()?
            && self.cassie.midge.schema_epoch()? == self.schema_epoch
            && (self.phase != BackupPhase::Header
                || self
                    .cassie
                    .midge
                    .data_epoch_for_database(&self.source_database)?
                    == self.data_epoch)
            && self.source_family_matches()?
            && self.cassie.midge.storage_layout_version()? == self.storage_layout_version
        {
            return Ok(());
        }
        self.phase = BackupPhase::Failed;
        self.snapshot = None;
        self.pending.clear();
        self.data_page.clear();
        Err(CassieError::Storage(
            "database backup source changed during catalog capture or streaming; begin a new backup"
                .to_string(),
        ))
    }

    fn source_family_matches(&self) -> Result<bool, CassieError> {
        Ok(self
            .cassie
            .midge
            .get_database(&self.source_database)?
            .is_some_and(|metadata| metadata.physical_family == self.source_physical_family))
    }

    fn enqueue_frame(&mut self, tag: u8, payload: &[u8]) {
        let body_len = payload.len().saturating_add(1);
        self.pending
            .extend((u32::try_from(body_len).unwrap_or(u32::MAX)).to_be_bytes());
        self.pending.push_back(tag);
        self.pending.extend(payload.iter().copied());
    }
}

pub struct DatabaseRestoreSession {
    cassie: Cassie,
    staged: Option<StagedDatabaseFamily>,
    input: Vec<u8>,
    phase: RestorePhase,
    header: Option<DatabaseImageHeader>,
    catalog_entries: Vec<(Vec<u8>, Vec<u8>)>,
    catalog_memory: QueryMemoryReservation,
    controls: QueryExecutionControls,
    cancellation: QueryCancellationHandle,
    writes: staged_writes::StagedWrites,
    hasher: Sha256,
    catalog_count: u64,
    data_count: u64,
}

impl DatabaseRestoreSession {
    /// Push one arbitrary fragment of the image stream.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed, truncated, incompatible, or corrupt
    /// frames, and when staged data cannot be written. An error leaves the
    /// staged target invisible, and the session can only be aborted.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), CassieError> {
        match self.phase {
            RestorePhase::Closed => {
                return Err(CassieError::Execution(
                    "database restore session is already closed".to_string(),
                ))
            }
            RestorePhase::Failed => {
                return Err(CassieError::Execution(
                    "database restore failed; abort it and begin a new restore".to_string(),
                ))
            }
            _ => {}
        }
        let mut input = std::mem::take(&mut self.input);
        input.extend_from_slice(chunk);
        match self.accept_frames(&input) {
            Ok(accepted) => {
                input.drain(..accepted);
                self.input = input;
                Ok(())
            }
            Err(error) => {
                self.phase = RestorePhase::Failed;
                Err(error)
            }
        }
    }

    /// Accepts each complete frame of `input` and returns the bytes they take.
    fn accept_frames(&mut self, input: &[u8]) -> Result<usize, CassieError> {
        let mut rest = input;
        loop {
            if matches!(self.phase, RestorePhase::Magic) {
                let Some((magic, frames)) = rest.split_at_checked(DATABASE_IMAGE_MAGIC.len())
                else {
                    break;
                };
                if magic != DATABASE_IMAGE_MAGIC {
                    return Err(CassieError::Parse(
                        "invalid database image magic".to_string(),
                    ));
                }
                rest = frames;
                self.phase = RestorePhase::Header;
            }
            if matches!(self.phase, RestorePhase::Footer) {
                if rest.is_empty() {
                    break;
                }
                return Err(CassieError::Parse(
                    "database image contains data after footer".to_string(),
                ));
            }
            let Some((length, frames)) = rest.split_first_chunk::<4>() else {
                break;
            };
            let length = u32::from_be_bytes(*length) as usize;
            if length == 0 || length > MAX_IMAGE_FRAME_BYTES {
                return Err(CassieError::Parse(
                    "database image frame length is invalid".to_string(),
                ));
            }
            let Some((body, frames)) = frames.split_at_checked(length) else {
                break;
            };
            self.accept_frame(body[0], &body[1..])?;
            rest = frames;
        }
        Ok(input.len() - rest.len())
    }

    fn accept_frame(&mut self, tag: u8, payload: &[u8]) -> Result<(), CassieError> {
        match tag {
            FRAME_HEADER => self.accept_header(payload),
            FRAME_CATALOG => self.accept_catalog(payload),
            FRAME_DATA => self.accept_data(payload),
            FRAME_FOOTER => self.accept_footer(payload),
            _ => Err(CassieError::Parse(
                "unknown database image frame".to_string(),
            )),
        }
    }

    /// Commit the staged family and catalog records, making the target visible.
    ///
    /// # Errors
    ///
    /// Returns an error if the image is incomplete, target preparation fails,
    /// or native publication fails. The target cannot be aborted through this
    /// session after publication, including when the final cache update fails.
    pub fn finish(&mut self) -> Result<(), CassieError> {
        self.cassie.check_storage_recovery_required()?;
        if matches!(self.phase, RestorePhase::Closed) {
            return Err(CassieError::Execution(
                "database restore session is already closed".to_string(),
            ));
        }
        if !self.input.is_empty()
            || self.header.is_none()
            || !matches!(self.phase, RestorePhase::Footer)
        {
            return Err(CassieError::Parse(
                "database image ended before a complete footer".to_string(),
            ));
        }
        let header = self
            .header
            .as_ref()
            .ok_or_else(|| CassieError::Parse("database image header is missing".to_string()))?;
        self.cassie
            .midge
            .require_storage_layout_version(&header.storage_layout_version)?;
        self.controls.check_interruption()?;
        self.cassie.check_storage_recovery_required()?;
        let staged = self.staged.take().ok_or_else(|| {
            CassieError::Execution("database restore staging is unavailable".to_string())
        })?;
        let publication = self.cassie.publish_database_restore(
            &staged,
            &header.source_database,
            &header.storage_layout_version,
            &std::mem::take(&mut self.catalog_entries),
            &self.cancellation,
        );
        self.catalog_memory.shrink_to(0);
        self.phase = RestorePhase::Closed;
        publication
    }

    /// Remove staged data and journal state without exposing the target.
    ///
    /// # Errors
    ///
    /// Returns an error if staged cleanup cannot be persisted.
    pub fn abort(&mut self) -> Result<(), CassieError> {
        if matches!(self.phase, RestorePhase::Closed) {
            return Ok(());
        }
        if let Some(staged) = &self.staged {
            self.cassie.midge.abort_staged_database_family(staged)?;
        }
        self.staged = None;
        self.phase = RestorePhase::Closed;
        Ok(())
    }

    fn accept_header(&mut self, payload: &[u8]) -> Result<(), CassieError> {
        if !matches!(self.phase, RestorePhase::Header) {
            return Err(CassieError::Parse(
                "database image contains multiple headers".to_string(),
            ));
        }
        let header: DatabaseImageHeader = serde_json::from_slice(payload).map_err(|error| {
            CassieError::Parse(format!("invalid database image header: {error}"))
        })?;
        if !cassie_storage::adapter::Midge::supports_storage_layout_version(
            &header.storage_layout_version,
        ) || !match header.image_version {
            DATABASE_IMAGE_VERSION => {
                header.storage_layout_version == V1_LAYOUT_VERSION
                    && header.integrity == V1_INTEGRITY
            }
            DATABASE_IMAGE_VERSION_WITH_PROTECTED_HEADER => {
                header.storage_layout_version != V1_LAYOUT_VERSION
                    && header.integrity == V2_INTEGRITY
            }
            _ => false,
        } {
            return Err(CassieError::Unsupported(
                "database image version or storage layout is incompatible".to_string(),
            ));
        }
        if header.image_version == DATABASE_IMAGE_VERSION_WITH_PROTECTED_HEADER {
            self.hasher.update([FRAME_HEADER]);
            self.hasher.update(payload);
        }
        self.header = Some(header);
        self.phase = RestorePhase::Catalog;
        Ok(())
    }

    fn accept_catalog(&mut self, payload: &[u8]) -> Result<(), CassieError> {
        if !matches!(self.phase, RestorePhase::Catalog) {
            return Err(CassieError::Parse(
                "database image catalog appeared after data".to_string(),
            ));
        }
        let (key, value) = decode_entry_frame(payload)?;
        let source_database = &self
            .header
            .as_ref()
            .ok_or_else(|| CassieError::Parse("database image header is missing".to_string()))?
            .source_database;
        cassie_storage::adapter::validate_database_catalog_entry(&key, &value, source_database)?;
        self.hasher
            .update(frame_integrity_bytes(FRAME_CATALOG, &key, &value));
        let retained = key
            .capacity()
            .checked_add(value.capacity())
            .and_then(|bytes| bytes.checked_add(std::mem::size_of::<(Vec<u8>, Vec<u8>)>()))
            .ok_or_else(|| CassieError::ResourceLimit("restore catalog entry overflow".into()))?;
        let required_capacity = self.catalog_entries.len().saturating_add(1);
        let (next_capacity, growth) = if required_capacity > self.catalog_entries.capacity() {
            let next = self.catalog_entries.capacity().saturating_mul(2).max(4);
            let growth = next
                .checked_sub(self.catalog_entries.capacity())
                .and_then(|entries| entries.checked_mul(std::mem::size_of::<(Vec<u8>, Vec<u8>)>()))
                .ok_or_else(|| {
                    CassieError::ResourceLimit("restore catalog directory overflow".into())
                })?;
            (next, growth)
        } else {
            (self.catalog_entries.capacity(), 0)
        };
        let admission = retained.checked_add(growth).ok_or_else(|| {
            CassieError::ResourceLimit("restore catalog admission overflow".into())
        })?;
        if self.catalog_memory.bytes().saturating_add(admission) > MAX_IMAGE_CATALOG_BYTES {
            return Err(CassieError::ResourceLimit(
                "restore catalog exceeds the admitted image catalog limit".into(),
            ));
        }
        self.controls.check_interruption()?;
        if required_capacity > self.catalog_entries.capacity() {
            self.catalog_memory.try_grow(admission)?;
            self.catalog_entries
                .try_reserve_exact(next_capacity - self.catalog_entries.capacity())
                .map_err(|error| {
                    CassieError::ResourceLimit(format!(
                        "unable to allocate restore catalog directory: {error}"
                    ))
                })?;
        } else {
            self.catalog_memory.try_grow(retained)?;
        }
        self.catalog_count = self.catalog_count.saturating_add(1);
        let reserved =
            self.catalog_entries.capacity() >= self.catalog_entries.len().saturating_add(1);
        if !reserved {
            return Err(CassieError::ResourceLimit(
                "allocator exceeded admitted restore catalog directory".into(),
            ));
        }
        self.catalog_entries.push((key, value));
        Ok(())
    }

    fn accept_data(&mut self, payload: &[u8]) -> Result<(), CassieError> {
        if !matches!(self.phase, RestorePhase::Catalog | RestorePhase::Data) {
            return Err(CassieError::Parse(
                "database image data appeared before a valid header".to_string(),
            ));
        }
        let (key, value) = decode_entry_frame(payload)?;
        self.hasher
            .update(frame_integrity_bytes(FRAME_DATA, &key, &value));
        self.data_count = self.data_count.saturating_add(1);
        self.phase = RestorePhase::Data;
        if !cassie_storage::adapter::graph_catalog_entries::is_clone_excluded_identity_entry(&key) {
            let staged = staged_family(self.staged.as_ref())?;
            let stored = cassie_storage::adapter::rewrite_database_data_entry(
                &key,
                &value,
                &staged.metadata.name,
            )?;
            self.writes
                .push(&self.cassie.midge, staged, (key, stored))?;
        }
        Ok(())
    }

    fn accept_footer(&mut self, payload: &[u8]) -> Result<(), CassieError> {
        if !matches!(self.phase, RestorePhase::Catalog | RestorePhase::Data) {
            return Err(CassieError::Parse(
                "database image contains multiple footers".to_string(),
            ));
        }
        let footer: DatabaseImageFooter = serde_json::from_slice(payload).map_err(|error| {
            CassieError::Parse(format!("invalid database image footer: {error}"))
        })?;
        if footer.catalog_entries != self.catalog_count
            || footer.data_entries != self.data_count
            || footer.checksum_sha256 != hex_digest(&self.hasher)
        {
            return Err(CassieError::Storage(
                "database image checksum or entry count mismatch".to_string(),
            ));
        }
        self.writes
            .commit(&self.cassie.midge, staged_family(self.staged.as_ref())?)?;
        self.phase = RestorePhase::Footer;
        Ok(())
    }
}

fn staged_family(
    staged: Option<&StagedDatabaseFamily>,
) -> Result<&StagedDatabaseFamily, CassieError> {
    staged.ok_or_else(|| {
        CassieError::Execution("database restore staging is unavailable".to_string())
    })
}

impl Drop for DatabaseRestoreSession {
    fn drop(&mut self) {
        let _ = self.abort();
    }
}

impl Cassie {
    /// Begin a logical, database-scoped streaming backup.
    ///
    /// # Errors
    ///
    /// Returns an error if the source database or its family is unavailable.
    pub fn begin_database_backup(
        &self,
        database: &str,
    ) -> Result<DatabaseBackupStream, CassieError> {
        self.begin_cancelable_database_backup(database, &QueryCancellationHandle::new())
    }

    /// Begin a backup that ends at its next chunk once `cancellation` fires.
    ///
    /// # Errors
    ///
    /// Returns an error if the source database or its family is unavailable, or
    /// if the backup is canceled.
    #[doc(hidden)]
    pub fn begin_cancelable_database_backup(
        &self,
        database: &str,
        cancellation: &QueryCancellationHandle,
    ) -> Result<DatabaseBackupStream, CassieError> {
        let metadata = self.midge.get_database(database)?.ok_or_else(|| {
            CassieError::NotFound(format!("database '{database}' does not exist"))
        })?;
        let schema_epoch = self.midge.schema_epoch()?;
        let storage_layout_version = self.midge.storage_layout_version()?;
        let controls = self
            .runtime
            .query_controls_with_cancellation(std::time::Instant::now(), cancellation.clone());
        let snapshot = NativeStatementSnapshot::capture(
            &self.midge,
            database,
            &controls.storage_request(),
            false,
        )?;
        let raw_entries = {
            let _read = NativeStatementReadScope::enter(Some(&snapshot), None);
            self.midge.database_catalog_entries(database)?
        };
        let skip_reserved =
            cassie_storage::adapter::graph_catalog_entries::owns_reserved_schema(&raw_entries);
        let mut stream = DatabaseBackupStream {
            cassie: self.clone(),
            cancellation: cancellation.clone(),
            source_database: metadata.name.clone(),
            source_physical_family: metadata.physical_family,
            schema_epoch,
            data_epoch: snapshot.data_epoch(),
            snapshot: Some(snapshot),
            storage_layout_version,
            catalog_entries:
                cassie_storage::adapter::graph_catalog_entries::without_reserved_objects(
                    raw_entries,
                ),
            skip_reserved,
            catalog_index: 0,
            data_cursor: None,
            data_page: VecDeque::new(),
            data_exhausted: false,
            pending: VecDeque::new(),
            phase: BackupPhase::Header,
            hasher: Sha256::new(),
            catalog_count: 0,
            data_count: 0,
        };
        stream.ensure_source_unchanged()?;
        Ok(stream)
    }

    /// Begin a restore into a new logical database. The staged family is
    /// journaled and invisible until `finish` commits the catalog.
    ///
    /// # Errors
    ///
    /// Returns an error if the target name is invalid, the target already exists,
    /// or staging cannot start.
    pub fn begin_database_restore(
        &self,
        target_database: &str,
    ) -> Result<DatabaseRestoreSession, CassieError> {
        self.begin_cancelable_database_restore(target_database, &QueryCancellationHandle::new())
    }

    /// Begin a restore that fails once `cancellation` fires before publication.
    ///
    /// # Errors
    ///
    /// Returns an error if the target name is invalid, the target already exists,
    /// or staging cannot start.
    #[doc(hidden)]
    pub fn begin_cancelable_database_restore(
        &self,
        target_database: &str,
        cancellation: &QueryCancellationHandle,
    ) -> Result<DatabaseRestoreSession, CassieError> {
        let target_database = crate::sql::binder::normalize_database_name(target_database.trim())?;
        let staged = self.midge.stage_database_family(&target_database)?;
        let controls = self
            .runtime
            .query_controls_with_cancellation(std::time::Instant::now(), cancellation.clone());
        let catalog_memory = controls.reserve_query_memory(
            std::mem::size_of::<Vec<(Vec<u8>, Vec<u8>)>>()
                .saturating_add(2 * std::mem::size_of::<usize>()),
        )?;
        Ok(DatabaseRestoreSession {
            cassie: self.clone(),
            staged: Some(staged),
            input: Vec::new(),
            phase: RestorePhase::Magic,
            header: None,
            catalog_entries: Vec::new(),
            catalog_memory,
            controls,
            cancellation: cancellation.clone(),
            writes: staged_writes::StagedWrites::default(),
            hasher: Sha256::new(),
            catalog_count: 0,
            data_count: 0,
        })
    }
}

fn encode_entry_frame(key: &[u8], value: &[u8]) -> Result<Vec<u8>, CassieError> {
    let key_len = u32::try_from(key.len())
        .map_err(|_| CassieError::Unsupported("database image key is too large".to_string()))?;
    let value_len = u32::try_from(value.len())
        .map_err(|_| CassieError::Unsupported("database image value is too large".to_string()))?;
    let mut payload = Vec::with_capacity(8 + key.len() + value.len());
    payload.extend_from_slice(&key_len.to_be_bytes());
    payload.extend_from_slice(&value_len.to_be_bytes());
    payload.extend_from_slice(key);
    payload.extend_from_slice(value);
    Ok(payload)
}

fn decode_entry_frame(payload: &[u8]) -> Result<(Vec<u8>, Vec<u8>), CassieError> {
    if payload.len() < 8 {
        return Err(CassieError::Parse(
            "database image entry frame is truncated".to_string(),
        ));
    }
    let key_len = u32::from_be_bytes(
        payload[..4]
            .try_into()
            .map_err(|_| CassieError::Parse("invalid database image key length".to_string()))?,
    ) as usize;
    let value_len = u32::from_be_bytes(
        payload[4..8]
            .try_into()
            .map_err(|_| CassieError::Parse("invalid database image value length".to_string()))?,
    ) as usize;
    let expected = 8usize
        .checked_add(key_len)
        .and_then(|length| length.checked_add(value_len))
        .ok_or_else(|| CassieError::Parse("database image entry length overflow".to_string()))?;
    if expected != payload.len() {
        return Err(CassieError::Parse(
            "database image entry frame has invalid lengths".to_string(),
        ));
    }
    Ok((
        payload[8..8 + key_len].to_vec(),
        payload[8 + key_len..].to_vec(),
    ))
}

fn frame_integrity_bytes(tag: u8, key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(1 + 8 + key.len() + value.len());
    bytes.push(tag);
    bytes.extend_from_slice(&(u64::try_from(key.len()).unwrap_or(u64::MAX)).to_be_bytes());
    bytes.extend_from_slice(&(u64::try_from(value.len()).unwrap_or(u64::MAX)).to_be_bytes());
    bytes.extend_from_slice(key);
    bytes.extend_from_slice(value);
    bytes
}

fn hex_digest(hasher: &Sha256) -> String {
    let digest = hasher.clone().finalize();
    let mut output = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        output.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
#[path = "database_images/compatibility_tests.rs"]
mod compatibility_tests;

#[cfg(test)]
#[path = "database_images/publication_tests.rs"]
pub(super) mod publication_tests;

#[cfg(test)]
#[path = "database_images/staged_write_tests.rs"]
mod staged_write_tests;

#[cfg(test)]
#[path = "database_images/restored_record_tests.rs"]
mod restored_record_tests;
