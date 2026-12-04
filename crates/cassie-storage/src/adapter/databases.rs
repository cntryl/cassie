use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use cntryl_midge::ConflictPolicy;

use crate::catalog::RoleObjectGrantMeta;

use super::{
    collect_scan,
    database_catalog_rewrite::{
        catalog_entry_belongs_to_database, catalog_name_belongs_to_database, key_components,
        key_family, rewrite_catalog_value, rewrite_key_component, rewrite_string_list,
        validate_database_catalog_entry,
    },
    key_encoding,
    publication::DatabaseRetirement,
    CassieError, ColumnFamilyHandle, DatabaseMeta, Midge, Query, RawStorageEntry, TransactionMode,
};

#[cfg(test)]
mod cloud_lifecycle_tests;
mod lifecycle_recovery;
#[cfg(test)]
mod native_writer_create_tests;
#[cfg(any(test, feature = "storage-test-hooks"))]
mod retirement_test_hook;

/// The resolved physical owner of one logical database.
#[derive(Debug, Clone)]
pub struct DatabaseFamily {
    pub metadata: DatabaseMeta,
    pub handle: ColumnFamilyHandle,
}

#[derive(Debug)]
#[doc(hidden)]
pub enum DatabaseCreateOutcome {
    Existing(DatabaseMeta),
    Created(DatabaseMeta),
}

#[derive(Debug, Clone)]
pub struct StagedDatabaseFamily {
    pub metadata: DatabaseMeta,
    pub handle: ColumnFamilyHandle,
    operation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum DatabaseLifecycleKind {
    Create,
    Drop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DatabaseLifecycleRecord {
    operation_id: String,
    kind: DatabaseLifecycleKind,
    name: String,
    physical_family: String,
}

fn database_owner_changed(expected: &DatabaseMeta) -> CassieError {
    CassieError::NotFound(format!(
        "database '{}' no longer owns the family selected for publication",
        expected.name
    ))
}

impl Midge {
    /// Create the initial logical database without recursing through the public
    /// `ensure_families_ready` path. This is called while the baseline fixed families
    /// are being bootstrapped.
    pub(super) fn ensure_default_database(
        &self,
        schema: &ColumnFamilyHandle,
    ) -> Result<DatabaseFamily, CassieError> {
        let tx = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadWrite)?;
        if let Some(metadata) = Self::load_database_from_tx(&tx, &self.default_database)? {
            drop(tx);
            return self.resolve_database_family(&metadata);
        }

        let metadata = DatabaseMeta::new(&self.default_database, None);
        let record = DatabaseLifecycleRecord {
            operation_id: Uuid::new_v4().to_string(),
            kind: DatabaseLifecycleKind::Create,
            name: metadata.name.clone(),
            physical_family: metadata.physical_family.clone(),
        };
        let handle = self.create_journaled_physical_family(tx, &record)?;
        let mut finalize = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadWrite)?;
        Self::write_database_metadata(&mut finalize, &metadata)?;
        Self::delete_lifecycle_record(&mut finalize, &record.operation_id)?;
        finalize
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(DatabaseFamily { metadata, handle })
    }

    /// Replay a database family lifecycle journal before the registry is used.
    pub(super) fn replay_database_lifecycle_operations(
        &self,
        schema: &ColumnFamilyHandle,
    ) -> Result<(), CassieError> {
        self.publication
            .family(schema.id())
            .with_current_operation(|| self.replay_database_lifecycle_under_guard(schema))
    }

    pub(super) fn load_database_families(
        &self,
        schema: &ColumnFamilyHandle,
    ) -> Result<BTreeMap<String, DatabaseFamily>, CassieError> {
        let tx = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadOnly)?;
        let mut names = Self::load_databases(&tx)?;
        if names.is_empty() {
            let scan = collect_scan(
                tx.scan(&Query::new().prefix(Self::database_prefix().into()))
                    .map_err(CassieError::from)?,
            )?;
            for (_key, raw_value) in scan {
                if let Ok(metadata) = serde_json::from_slice::<DatabaseMeta>(&raw_value) {
                    names.push(metadata.name);
                }
            }
        }

        names.sort_by_key(|name| name.to_ascii_lowercase());
        names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        let mut families = BTreeMap::new();
        for name in names {
            let Some(metadata) = Self::load_database_from_tx(&tx, &name)? else {
                return Err(CassieError::StorageBootstrap(format!(
                    "database registry references missing database '{name}'"
                )));
            };
            let family = self.resolve_database_family(&metadata)?;
            let normalized = metadata.name.to_ascii_lowercase();
            if families.insert(normalized, family).is_some() {
                return Err(CassieError::StorageBootstrap(format!(
                    "duplicate database registry entry '{name}'"
                )));
            }
        }
        let registered_families = families
            .values()
            .map(|family| family.metadata.physical_family.clone())
            .collect::<std::collections::HashSet<_>>();
        for family in self
            .engine
            .list_column_families()
            .map_err(CassieError::from)?
        {
            if family.name().starts_with("db-") && !registered_families.contains(family.name()) {
                return Err(CassieError::StorageBootstrap(format!(
                    "orphan database column family '{}' is not registered",
                    family.name()
                )));
            }
        }
        Ok(families)
    }

    /// # Errors
    ///
    /// Returns an error if the database is absent or its physical family is
    /// missing from the Midge manifest.
    pub fn database_family(&self, database: &str) -> Result<ColumnFamilyHandle, CassieError> {
        self.ensure_families_ready()?;
        self.database_families
            .read()
            .get(&database.to_ascii_lowercase())
            .map(|family| family.handle.clone())
            .ok_or_else(|| CassieError::NotFound(format!("database '{database}' does not exist")))
    }

    pub(crate) fn database_metadata(
        &self,
        database: &str,
    ) -> Result<Option<DatabaseMeta>, CassieError> {
        self.ensure_families_ready()?;
        let tx = self.begin_schema_readonly_tx()?;
        Self::load_database_from_tx(&tx, database)
    }

    /// Ensures a database exists, preserving any current owner found at entry.
    ///
    /// # Errors
    /// Returns an error if lifecycle publication fails or a competing create
    /// publishes the name after staging starts.
    pub fn create_database(
        &self,
        name: &str,
        description: Option<String>,
    ) -> Result<(), CassieError> {
        self.create_database_with_owner(name, description).map(drop)
    }

    /// Returns the exact metadata read or committed during database creation.
    ///
    /// # Errors
    /// Returns an error when the lifecycle journal, physical family, or registry cannot be published.
    #[doc(hidden)]
    pub fn create_database_with_owner(
        &self,
        name: &str,
        description: Option<String>,
    ) -> Result<DatabaseCreateOutcome, CassieError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CassieError::InvalidQuery(
                "database name cannot be empty".to_string(),
            ));
        }
        let schema = self.ensure_families_ready()?.schema.clone();
        let tx = self.begin_schema_tx_for_handle(&schema, TransactionMode::ReadWrite)?;
        if let Some(metadata) = Self::load_database_from_tx(&tx, name)? {
            drop(tx);
            let _ = self.resolve_database_family(&metadata)?;
            return Ok(DatabaseCreateOutcome::Existing(metadata));
        }

        let metadata = DatabaseMeta::new(name, description);
        let record = DatabaseLifecycleRecord {
            operation_id: Uuid::new_v4().to_string(),
            kind: DatabaseLifecycleKind::Create,
            name: metadata.name.clone(),
            physical_family: metadata.physical_family.clone(),
        };
        let handle = self.create_journaled_physical_family(tx, &record)?;
        let staged = StagedDatabaseFamily {
            metadata,
            handle,
            operation_id: record.operation_id,
        };
        super::schema_write_control::pause_before_schema_write_commit(
            super::schema_write_control::SchemaWritePausePoint::DatabaseCreateFinalize,
        );
        let result = self.publish_staged_database_family(staged.clone(), |_| {
            format!("database '{name}' was published while creation was staged")
        });
        if let Err(error) = result {
            let _ = self.abort_staged_database_family(&staged);
            return Err(error);
        }
        Ok(DatabaseCreateOutcome::Created(staged.metadata))
    }

    /// Checks for retained rows or catalog entries without changing the database.
    /// The drop operation holds the publication gate through this check.
    ///
    /// # Errors
    ///
    /// Returns an error if the database does not exist or is not empty.
    pub fn ensure_database_droppable(&self, name: &str) -> Result<(), CassieError> {
        let metadata = self
            .database_metadata(name)?
            .ok_or_else(|| CassieError::NotFound(format!("database '{name}' does not exist")))?;
        let handle = self.resolve_database_family(&metadata)?.handle;
        let data_tx = self.begin_raw_adapter_tx(handle.id(), TransactionMode::ReadOnly)?;
        let pending_cleanup = data_tx
            .scan(&Query::new().prefix(Self::schema_cleanup_prefix().into()))
            .map_err(CassieError::from)?
            .next()
            .transpose()
            .map_err(CassieError::from)?
            .is_some();
        if pending_cleanup {
            return Err(CassieError::Transaction {
                kind: super::TransactionErrorKind::LockNotAvailable,
                message: format!(
                    "database '{}' has deferred schema cleanup; retry DROP DATABASE",
                    metadata.name
                ),
            });
        }
        let has_data = collect_scan(data_tx.scan(&Query::new()).map_err(CassieError::from)?)?
            .into_iter()
            .any(|(key, _)| key_encoding::is_retained_database_data_key(&key));
        if has_data {
            return Err(CassieError::Unsupported(format!(
                "database '{}' is not empty",
                metadata.name
            )));
        }
        let catalog_entries = super::graph_catalog_entries::without_reserved_objects(
            self.database_catalog_entries(name)?,
        );
        if catalog_entries
            .iter()
            .any(|(key, _)| is_database_catalog_data_key(key))
        {
            return Err(CassieError::Unsupported(format!(
                "database '{}' is not empty",
                metadata.name
            )));
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error if the database is not empty or its lifecycle cannot be
    /// completed atomically enough for startup recovery to finish it.
    pub fn drop_database(&self, name: &str) -> Result<(), CassieError> {
        self.drop_database_with_retirement(name, |_| {})
    }

    /// Notify the engine of confirmed logical retirement before physical cleanup.
    /// The observer runs under publication guards and updates only live catalogs.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::drop_database`].
    #[doc(hidden)]
    pub fn drop_database_with_retirement(
        &self,
        name: &str,
        on_retirement: impl FnOnce(&DatabaseMeta),
    ) -> Result<(), CassieError> {
        let schema = self.ensure_families_ready()?.schema.clone();
        let metadata = self
            .database_metadata(name)?
            .ok_or_else(|| CassieError::NotFound(format!("database '{name}' does not exist")))?;
        let family = self.resolve_database_family(&metadata)?.handle.id();
        #[cfg(test)]
        publication_tests::pause_after_drop_resolution();
        let publication = self.publication.family(family);
        publication.with_current_operation(|| {
            self.ensure_database_droppable(name)?;
            #[cfg(test)]
            publication_tests::pause_after_drop_empty_check();

            let mut retirement =
                self.publication
                    .begin_database_retirement(family, &publication, name)?;
            self.with_schema_publication(|| {
                self.finish_verified_database_drop(
                    &schema,
                    &metadata,
                    &mut retirement,
                    on_retirement,
                )
            })
        })
    }

    fn finish_verified_database_drop(
        &self,
        schema: &ColumnFamilyHandle,
        metadata: &DatabaseMeta,
        retirement: &mut DatabaseRetirement<'_>,
        on_retirement: impl FnOnce(&DatabaseMeta),
    ) -> Result<(), CassieError> {
        let record = DatabaseLifecycleRecord {
            operation_id: Uuid::new_v4().to_string(),
            kind: DatabaseLifecycleKind::Drop,
            name: metadata.name.clone(),
            physical_family: metadata.physical_family.clone(),
        };
        let mut journal = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadWrite)?;
        Self::assert_drop_owner(&mut journal, metadata)?;
        Self::write_lifecycle_record(&mut journal, &record)?;
        journal
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)?;

        let mut catalog = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadWrite)?;
        Self::assert_drop_owner(&mut catalog, metadata)?;
        catalog
            .delete(Self::database_key(&metadata.name))
            .map_err(CassieError::from)?;
        let mut databases = Self::load_databases(&catalog)?;
        databases.retain(|entry| !entry.eq_ignore_ascii_case(&metadata.name));
        Self::save_databases(&mut catalog, &databases)?;
        let role_grants = collect_scan(
            catalog
                .scan(&Query::new().prefix(Self::role_object_grant_prefix().into()))
                .map_err(CassieError::from)?,
        )?;
        for (key, value) in role_grants {
            let grant: RoleObjectGrantMeta = serde_json::from_slice(&value).map_err(|error| {
                CassieError::Parse(format!("invalid role object grant metadata: {error}"))
            })?;
            if grant.database_family == metadata.physical_family {
                catalog.delete(key).map_err(CassieError::from)?;
            }
        }
        let catalog_sequence = self.commit_before_family_change(catalog)?;

        retirement.mark_registry_retired();
        self.database_families
            .write()
            .remove(&metadata.name.to_ascii_lowercase());
        on_retirement(metadata);
        #[cfg(any(test, feature = "storage-test-hooks"))]
        retirement_test_hook::observe_retirement();
        let drop_result = self
            .wait_before_family_change(catalog_sequence)
            .and_then(|()| self.drop_physical_family_if_present(&metadata.physical_family));
        if let Err(error) = drop_result {
            self.publication.retain_incomplete_retirement(retirement);
            return Err(error);
        }

        let mut cleanup = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadWrite)?;
        Self::delete_lifecycle_record(&mut cleanup, &record.operation_id)?;
        cleanup
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    // Resolving a name and acquiring its family gate are separate operations.
    // A prior DROP can retire that gate and publish a new owner in between.
    fn assert_drop_owner(
        tx: &mut super::AdapterTransaction,
        expected: &DatabaseMeta,
    ) -> Result<(), CassieError> {
        let key = Self::database_key(&expected.name);
        let changed = || {
            CassieError::NotFound(format!(
                "database '{}' no longer refers to the family selected for DROP",
                expected.name
            ))
        };
        let bytes = tx
            .get(&key)
            .map_err(CassieError::from)?
            .ok_or_else(changed)?;
        let current: DatabaseMeta = serde_json::from_slice(&bytes)
            .map_err(|error| CassieError::Parse(format!("invalid database metadata: {error}")))?;
        if current.physical_family != expected.physical_family {
            return Err(changed());
        }
        tx.assert_value(key, Some(bytes.to_vec()))
            .map_err(CassieError::from)
    }

    ///
    /// # Errors
    /// Returns an error when database catalog entries cannot be read or validated.
    pub fn database_catalog_entries(
        &self,
        database: &str,
    ) -> Result<Vec<RawStorageEntry>, CassieError> {
        let entries = self.raw_scan_prefix_database(database, b"")?;
        let mut scoped_entries = Vec::new();
        for (key, value) in entries {
            if !catalog_entry_belongs_to_database(&key, &value, database) {
                continue;
            }
            if matches!(key_family(&key), Some("collections" | "namespaces")) {
                let values: Vec<String> = serde_json::from_slice(&value).map_err(|error| {
                    CassieError::Parse(format!("invalid database catalog list: {error}"))
                })?;
                let values = values
                    .into_iter()
                    .filter(|value| catalog_name_belongs_to_database(value, database))
                    .collect::<Vec<_>>();
                if values.is_empty() {
                    continue;
                }
                let value = serde_json::to_vec(&values)
                    .map_err(|error| CassieError::Parse(error.to_string()))?;
                scoped_entries.push((key, value));
            } else {
                scoped_entries.push((key, value));
            }
        }
        Ok(scoped_entries)
    }

    ///
    /// # Errors
    /// Returns an error when the database name cannot be staged or the native family cannot be created.
    pub fn stage_database_family(&self, name: &str) -> Result<StagedDatabaseFamily, CassieError> {
        self.ensure_families_ready()?;
        if self
            .database_families
            .read()
            .contains_key(&name.to_ascii_lowercase())
        {
            return Err(CassieError::Unsupported(format!(
                "database '{name}' already exists"
            )));
        }
        let metadata = DatabaseMeta::new(name, None);
        let operation_id = Uuid::new_v4().to_string();
        let record = DatabaseLifecycleRecord {
            operation_id: operation_id.clone(),
            kind: DatabaseLifecycleKind::Create,
            name: metadata.name.clone(),
            physical_family: metadata.physical_family.clone(),
        };
        let tx = self.begin_schema_rw_tx()?;
        let handle = self.create_journaled_physical_family(tx, &record)?;
        Ok(StagedDatabaseFamily {
            metadata,
            handle,
            operation_id,
        })
    }

    ///
    /// # Errors
    /// Returns an error when staged records cannot be written to the native family.
    pub fn write_staged_database_entries(
        &self,
        staged: &StagedDatabaseFamily,
        entries: &[(Vec<u8>, Vec<u8>)],
    ) -> Result<(), CassieError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadWrite)?;
        for (key, value) in entries {
            tx.put(key.clone(), value.clone(), None)
                .map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    ///
    /// # Errors
    /// Returns an error when the staged family cannot be published or the catalog checks fail.
    pub fn commit_staged_database_family(
        &self,
        staged: StagedDatabaseFamily,
        source_database: &str,
        catalog_entries: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), CassieError> {
        let cleanup = staged.clone();
        let result =
            self.commit_staged_database_family_inner(staged, source_database, catalog_entries);
        if result.is_err() {
            let _ = self.abort_staged_database_family(&cleanup);
        }
        result
    }

    fn commit_staged_database_family_inner(
        &self,
        staged: StagedDatabaseFamily,
        source_database: &str,
        catalog_entries: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), CassieError> {
        let occupied = |name: &str| format!("restore target database '{name}' already exists");
        if self.database_metadata(&staged.metadata.name)?.is_some() {
            return Err(CassieError::InvalidQuery(occupied(&staged.metadata.name)));
        }
        let mut data_tx =
            self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadWrite)?;
        for (key, value) in catalog_entries {
            validate_database_catalog_entry(&key, &value, source_database)?;
            let Some(family) = key_family(&key) else {
                return Err(CassieError::Parse(
                    "database image contains an invalid catalog key".to_string(),
                ));
            };
            match family {
                "layout" | "database-lifecycle" | "schema-epoch" | "databases" | "database" => {
                    continue
                }
                "collections" | "namespaces" => {
                    let values =
                        rewrite_string_list(&value, source_database, &staged.metadata.name)?;
                    data_tx
                        .put(
                            key,
                            serde_json::to_vec(&values)
                                .map_err(|error| CassieError::Parse(error.to_string()))?,
                            None,
                        )
                        .map_err(CassieError::from)?;
                    continue;
                }
                _ => {}
            }
            let key = rewrite_key_component(&key, source_database, &staged.metadata.name);
            let value =
                rewrite_catalog_value(family, &value, source_database, &staged.metadata.name)?;
            data_tx.put(key, value, None).map_err(CassieError::from)?;
        }
        data_tx
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)?;

        self.publish_staged_database_family(staged, occupied)
    }

    fn publish_staged_database_family(
        &self,
        staged: StagedDatabaseFamily,
        occupied: impl FnOnce(&str) -> String,
    ) -> Result<(), CassieError> {
        self.with_schema_publication(|| {
            let mut tx = self.begin_schema_rw_tx()?;
            if Self::load_database_from_tx(&tx, &staged.metadata.name)?.is_some() {
                return Err(CassieError::InvalidQuery(occupied(&staged.metadata.name)));
            }
            Self::write_database_metadata(&mut tx, &staged.metadata)?;
            Self::delete_lifecycle_record(&mut tx, &staged.operation_id)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
            let family = DatabaseFamily {
                metadata: staged.metadata,
                handle: staged.handle,
            };
            let name = family.metadata.name.to_ascii_lowercase();
            self.database_families.write().insert(name, family);
            Ok(())
        })
    }

    /// # Errors
    /// Returns an error when cleanup of the staged family fails.
    pub fn abort_staged_database_family(
        &self,
        staged: &StagedDatabaseFamily,
    ) -> Result<(), CassieError> {
        let _completion = super::NativePublicationControlScope::terminal_completion();
        self.drop_physical_family_if_present(&staged.metadata.physical_family)?;
        let mut tx = self.begin_schema_rw_tx()?;
        Self::delete_lifecycle_record(&mut tx, &staged.operation_id)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn resolve_database_family(
        &self,
        metadata: &DatabaseMeta,
    ) -> Result<DatabaseFamily, CassieError> {
        if metadata.physical_family == super::DEFAULT_FAMILY_NAME
            || metadata.physical_family == super::SCHEMA_FAMILY_NAME
            || metadata.physical_family == super::TEMP_FAMILY_NAME
        {
            return Err(CassieError::StorageBootstrap(format!(
                "database '{}' uses reserved physical family '{}'",
                metadata.name, metadata.physical_family
            )));
        }
        let handle = self
            .engine
            .get_column_family(&metadata.physical_family)
            .ok_or_else(|| {
                CassieError::StorageMissingFamily(format!(
                    "database '{}' requires missing column family '{}'",
                    metadata.name, metadata.physical_family
                ))
            })?;
        Ok(DatabaseFamily {
            metadata: metadata.clone(),
            handle,
        })
    }

    pub(super) fn with_schema_publication<T>(
        &self,
        operation: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let schema = self
            .engine
            .get_column_family(super::layout::SCHEMA_FAMILY_NAME)
            .ok_or_else(|| {
                CassieError::Storage(
                    "physical database publication requires the schema family".into(),
                )
            })?;
        self.publication
            .family(schema.id())
            .with_current_operation(operation)
    }

    /// Runs database metadata publication while the exact physical owner is current.
    ///
    /// # Errors
    /// Returns an error when the family was retired or the publication guards reject admission.
    #[doc(hidden)]
    pub fn with_database_owner<T>(
        &self,
        expected: &DatabaseMeta,
        operation: impl FnOnce() -> T,
    ) -> Result<T, CassieError> {
        let schema = self.ensure_families_ready()?.schema.clone();
        let handle = self.database_owner_handle(expected)?;
        self.publication
            .family(handle.id())
            .with_current_operation(|| {
                self.with_schema_publication(|| {
                    let stored = self.load_database_without_layout(&expected.name, &schema)?;
                    let registered = self
                        .database_families
                        .read()
                        .get(&expected.name.to_ascii_lowercase())
                        .is_some_and(|family| {
                            family.handle.id() == handle.id() && family.metadata == *expected
                        });
                    if !registered || stored.as_ref() != Some(expected) {
                        return Err(database_owner_changed(expected));
                    }
                    Ok(operation())
                })
            })
    }

    pub(super) fn database_owner_handle(
        &self,
        expected: &DatabaseMeta,
    ) -> Result<ColumnFamilyHandle, CassieError> {
        self.engine
            .get_column_family(&expected.physical_family)
            .ok_or_else(|| database_owner_changed(expected))
    }

    fn create_journaled_physical_family(
        &self,
        mut tx: super::AdapterTransaction,
        record: &DatabaseLifecycleRecord,
    ) -> Result<ColumnFamilyHandle, CassieError> {
        Self::write_lifecycle_record(&mut tx, record)?;
        let sequence = self.commit_before_family_change(tx)?;
        self.wait_before_family_change(sequence)?;
        self.create_physical_family(&record.physical_family)
    }

    // Cloud DDL publishes a native family change independently of WAL upload.
    // Its catalog prerequisite must survive the loss of the local cache first.
    fn commit_before_family_change(
        &self,
        tx: super::AdapterTransaction,
    ) -> Result<Option<u64>, CassieError> {
        let options = self.write_options_buffered();
        if options.is_cloud_async() {
            return tx
                .commit_with_native_sequence(options)
                .map(Some)
                .map_err(CassieError::from);
        }
        tx.commit(options).map_err(CassieError::from)?;
        Ok(None)
    }

    fn wait_before_family_change(&self, sequence: Option<u64>) -> Result<(), CassieError> {
        if let Some(sequence) = sequence {
            #[cfg(test)]
            cloud_lifecycle_tests::observe_before_fence(sequence);
            self.wait_for_cloud_wal_sequence(sequence)?;
        }
        Ok(())
    }

    fn create_physical_family(&self, name: &str) -> Result<ColumnFamilyHandle, CassieError> {
        self.create_physical_family_with(name, || {
            #[cfg(test)]
            native_writer_create_tests::observe_native_create(name);
            self.engine.create_column_family(name)
        })
    }

    fn create_physical_family_with(
        &self,
        name: &str,
        create: impl FnOnce() -> Result<ColumnFamilyHandle, cntryl_midge::MidgeError>,
    ) -> Result<ColumnFamilyHandle, CassieError> {
        self.with_schema_publication(|| {
            self.publication.ensure_recovered()?;
            if let Some(handle) = self.engine.get_column_family(name) {
                return Ok(handle);
            }
            self.publication
                .observe_native(create())
                .map_err(CassieError::from)
        })
    }

    fn drop_physical_family_if_present(&self, name: &str) -> Result<(), CassieError> {
        self.with_schema_publication(|| {
            if let Some(handle) = self.engine.get_column_family(name) {
                // Only unpublished families or logically verified empty databases reach here.
                self.publication.ensure_recovered()?;
                self.publication
                    .observe_native(
                        self.engine
                            .drop_column_family_discarding_unflushed(handle.id()),
                    )
                    .map_err(CassieError::from)?;
            }
            Ok(())
        })
    }

    fn begin_schema_tx_for_handle(
        &self,
        schema: &ColumnFamilyHandle,
        mode: TransactionMode,
    ) -> Result<super::AdapterTransaction, CassieError> {
        let mut tx = self.begin_raw_adapter_tx(schema.id(), mode)?;
        if mode == TransactionMode::ReadWrite {
            tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        }
        Ok(tx)
    }

    fn load_database_without_layout(
        &self,
        name: &str,
        schema: &ColumnFamilyHandle,
    ) -> Result<Option<DatabaseMeta>, CassieError> {
        let tx = self.begin_schema_tx_for_handle(schema, TransactionMode::ReadOnly)?;
        Self::load_database_from_tx(&tx, name)
    }

    fn write_database_metadata(
        tx: &mut crate::adapter::AdapterTransaction,
        metadata: &DatabaseMeta,
    ) -> Result<(), CassieError> {
        let value =
            serde_json::to_vec(metadata).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(Self::database_key(&metadata.name), value, None)
            .map_err(CassieError::from)?;
        let mut databases = Self::load_databases(tx)?;
        if !databases
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&metadata.name))
        {
            databases.push(metadata.name.clone());
            databases.sort_by_key(|entry| entry.to_ascii_lowercase());
            databases.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
            Self::save_databases(tx, &databases)?;
        }
        Ok(())
    }

    fn write_lifecycle_record(
        tx: &mut crate::adapter::AdapterTransaction,
        record: &DatabaseLifecycleRecord,
    ) -> Result<(), CassieError> {
        let value =
            serde_json::to_vec(record).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(
            key_encoding::database_lifecycle_key(&record.operation_id),
            value,
            None,
        )
        .map_err(CassieError::from)?;
        Ok(())
    }

    fn delete_lifecycle_record(
        tx: &mut crate::adapter::AdapterTransaction,
        operation_id: &str,
    ) -> Result<(), CassieError> {
        tx.delete(key_encoding::database_lifecycle_key(operation_id))
            .map_err(CassieError::from)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when the catalog value is malformed.
    pub(crate) fn load_database_from_tx(
        tx: &cntryl_midge::Transaction,
        name: &str,
    ) -> Result<Option<DatabaseMeta>, CassieError> {
        let Some(raw) = tx
            .get(&Self::database_key(name))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };

        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|error| CassieError::Parse(format!("invalid database metadata: {error}")))
    }

    /// # Errors
    ///
    /// Returns an error when catalog storage cannot be read.
    pub fn get_database(&self, name: &str) -> Result<Option<DatabaseMeta>, CassieError> {
        let tx = self.begin_schema_readonly_tx()?;
        Self::load_database_from_tx(&tx, name)
    }

    /// # Errors
    ///
    /// Returns an error when catalog storage cannot be read.
    pub fn list_databases(&self) -> Result<Vec<DatabaseMeta>, CassieError> {
        let tx = self.begin_schema_readonly_tx()?;
        let mut names = Self::load_databases(&tx)?;
        if names.is_empty() {
            let scan = collect_scan(
                tx.scan(&Query::new().prefix(Self::database_prefix().into()))
                    .map_err(CassieError::from)?,
            )?;
            let prefix = Self::database_prefix();
            for (raw_key, raw_value) in scan {
                if let Ok(metadata) = serde_json::from_slice::<DatabaseMeta>(&raw_value) {
                    names.push(metadata.name);
                    continue;
                }
                if let Some(name) = key_encoding::utf8_suffix_after_prefix(&raw_key, &prefix) {
                    names.push(name);
                }
            }
        }

        names.sort_by_key(|name| name.to_ascii_lowercase());
        names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        let mut databases = Vec::with_capacity(names.len());
        for name in names {
            if let Some(metadata) = Self::load_database_from_tx(&tx, &name)? {
                databases.push(metadata);
            }
        }
        databases.sort_by_key(|database| database.name.to_ascii_lowercase());
        Ok(databases)
    }
}

fn is_database_catalog_data_key(key: &[u8]) -> bool {
    match key_family(key) {
        Some("database" | "databases" | "namespaces") | None => false,
        Some("namespace") => key_components(key)
            .nth(4)
            .is_none_or(|schema| !schema.eq_ignore_ascii_case(b"public")),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::{catalog_entry_belongs_to_database, validate_database_catalog_entry};

    #[test]
    fn should_recognize_only_database_scoped_catalog_keys() {
        // Arrange
        let matching = super::super::key_encoding::collection_schema_key("analytics.public.docs");
        let foreign = super::super::key_encoding::collection_schema_key("other.public.docs");
        let role = super::super::key_encoding::role_key("injected_admin");

        // Act
        let matching_result = validate_database_catalog_entry(&matching, b"{}", "analytics");
        let foreign_result = validate_database_catalog_entry(&foreign, b"{}", "analytics");
        let role_result = validate_database_catalog_entry(&role, b"{}", "analytics");

        // Assert
        assert!(catalog_entry_belongs_to_database(
            &matching,
            b"{}",
            "analytics"
        ));
        assert!(matching_result.is_ok());
        assert!(foreign_result.is_err());
        assert!(role_result.is_err());
    }
}

#[cfg(test)]
#[path = "databases/publication_tests.rs"]
mod publication_tests;

#[cfg(feature = "storage-test-hooks")]
#[path = "databases/create_retry_test_hooks.rs"]
pub mod create_retry_test_hooks;
