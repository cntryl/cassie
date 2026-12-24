use super::super::index_publication::{PendingIndexPublication, PublicationCaller};
use super::super::{check_index_publication_failure_point, CassieError, IndexMeta, Midge};

impl Midge {
    /// Renames an index and persists its constraint metadata in one data transaction.
    /// The caller must hold the collection's canonical write gate.
    ///
    /// # Errors
    ///
    /// Returns an error when the source is missing, the destination exists, or storage fails.
    pub fn rename_index_and_constraints_with_held_collection_gate<A>(
        &self,
        collection: &str,
        current_name: &str,
        next_name: &str,
        constraints: &[crate::catalog::FieldConstraint<A>],
    ) -> Result<IndexMeta, CassieError> {
        self.require_constraint_definitions(constraints)?;
        let collection = self.canonical_collection_name(collection);
        if self.has_prepared_index_publication(&collection, current_name)?
            || self.has_prepared_index_publication(&collection, next_name)?
        {
            return Err(CassieError::Unsupported(
                "pending index publication requires recovery before index rename".to_owned(),
            ));
        }
        self.ensure_no_pending_index_cleanup(&collection, next_name)?;
        let current_key = Midge::index_key(&collection, current_name);
        let next_key = Midge::index_key(&collection, next_name);
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        let raw = tx
            .get(&current_key)
            .map_err(CassieError::from)?
            .ok_or_else(|| CassieError::CatalogObjectNotFound {
                kind: crate::adapter::CatalogObjectKind::Index,
                name: current_name.to_string(),
            })?;
        if current_key != next_key && tx.get(&next_key).map_err(CassieError::from)?.is_some() {
            return Err(CassieError::CatalogObjectAlreadyExists {
                kind: crate::adapter::CatalogObjectKind::Index,
                name: next_name.to_string(),
            });
        }
        let mut metadata: IndexMeta = serde_json::from_slice(&raw)
            .map_err(|error| CassieError::Parse(format!("invalid index metadata: {error}")))?;
        cassie_sql::definition_guard::index(
            metadata.definition_semantics_version,
            &metadata.expressions,
            metadata.predicate.as_deref(),
        )?;
        metadata.preserve_identity_before_name_change();
        metadata.name = next_name.to_string();
        if current_key != next_key {
            tx.delete(current_key).map_err(CassieError::from)?;
        }
        tx.put(
            next_key,
            serde_json::to_vec(&metadata).map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.put(
            Midge::constraints_key(&collection),
            serde_json::to_vec(constraints)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(metadata)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn put_index(&self, metadata: &IndexMeta) -> Result<(), CassieError> {
        {
            let collection = self.canonical_collection_name(&metadata.collection);
            let gate = self.collection_write_gate(&collection);
            let _guard = gate.lock();
            self.ensure_no_observed_prepared_index_publications(&collection)?;
            #[cfg(any(test, feature = "storage-test-hooks"))]
            journal_observation::after_journal_check();
            let publication = self.prepare_index_for_publication(metadata)?;
            #[cfg(test)]
            isolation_tests::after_index_prepared();
            check_index_publication_failure_point()?;
            self.publish_prepared_index_locked(publication, PublicationCaller::Statement)?;
        }
        Ok(())
    }

    /// Updates durable index metadata and publishes the catalog update under one collection gate.
    ///
    /// The update runs against the latest metadata while holding the collection write gate.
    /// After commit, `publish` runs before that gate is released. Relation and storage
    /// identities cannot change through this operation.
    ///
    /// # Errors
    ///
    /// Returns an error when the index no longer exists, its identity changes, or storage fails.
    pub fn update_index_metadata(
        &self,
        collection: &str,
        name: &str,
        update: impl FnOnce(&mut IndexMeta) -> Result<(), CassieError>,
        publish: impl FnOnce(IndexMeta),
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        let key = Self::index_key(&collection, name);
        let raw = tx.get(&key).map_err(CassieError::from)?;
        let mut metadata: IndexMeta = raw
            .ok_or_else(|| CassieError::CatalogObjectNotFound {
                kind: crate::adapter::CatalogObjectKind::Index,
                name: name.to_string(),
            })
            .and_then(|raw| {
                serde_json::from_slice(&raw)
                    .map_err(|error| CassieError::Parse(format!("invalid index metadata: {error}")))
            })?;
        cassie_sql::definition_guard::index(
            metadata.definition_semantics_version,
            &metadata.expressions,
            metadata.predicate.as_deref(),
        )?;
        let identity = (
            metadata.kind,
            metadata.collection.clone(),
            metadata.name.clone(),
            metadata.relation_id(),
            metadata.storage_id(),
            metadata.access_method().to_string(),
        );
        let definition_version = metadata.definition_semantics_version;
        update(&mut metadata)?;
        if metadata.kind != identity.0
            || metadata.collection != identity.1
            || metadata.name != identity.2
            || metadata.relation_id() != identity.3
            || metadata.storage_id() != identity.4
            || metadata.access_method() != identity.5
        {
            return Err(CassieError::Execution(
                "index metadata replacement cannot change index identity".to_string(),
            ));
        }
        cassie_sql::definition_guard::index(
            metadata.definition_semantics_version,
            &metadata.expressions,
            metadata.predicate.as_deref(),
        )?;
        if metadata.definition_semantics_version != definition_version {
            return Err(CassieError::Unsupported(
                "index metadata update cannot change index definition version".to_string(),
            ));
        }
        tx.put(
            key,
            serde_json::to_vec(&metadata).map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        publish(metadata);
        Ok(())
    }

    /// Publishes an index while the caller owns the index collection's canonical write gate.
    ///
    /// This does not acquire the referential gate or replay other pending index publications.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn put_index_with_held_collection_gate(
        &self,
        metadata: &IndexMeta,
    ) -> Result<(), CassieError> {
        if self.has_prepared_index_publication(&metadata.collection, &metadata.name)? {
            return Err(CassieError::Unsupported(
                "pending index publication requires recovery before reusing this index name"
                    .to_owned(),
            ));
        }
        let publication = self.prepare_index_for_publication(metadata)?;
        check_index_publication_failure_point()?;
        self.publish_prepared_index_locked(publication, PublicationCaller::Statement)
    }

    /// Removes an index that a statement built before it failed. Neither the
    /// deadline nor the cancel request of that statement stops this.
    ///
    /// # Errors
    ///
    /// Returns an error when storage cannot remove the index.
    pub fn discard_built_index(&self, collection: &str, name: &str) -> Result<(), CassieError> {
        let _cleanup = super::super::NativePublicationControlScope::terminal_completion();
        let _fresh_reads = super::super::NativeStatementReadScope::enter(None, None);
        let Some(index) = self.get_index(collection, name)? else {
            return Ok(());
        };
        self.delete_index(&index.collection, &index.name)?;
        // Now unpublished, so this removes its unique reservations as well.
        self.delete_unpublished_index_data(&index)
    }

    fn prepare_index_for_publication(
        &self,
        metadata: &IndexMeta,
    ) -> Result<PendingIndexPublication, CassieError> {
        let metadata = self.prepare_index_metadata(metadata)?;
        self.prepare_exact_jsonb_index_layout(&metadata)?;
        self.prepare_index_publication(&metadata)
    }

    pub(in crate::adapter) fn prepare_index_metadata(
        &self,
        metadata: &IndexMeta,
    ) -> Result<IndexMeta, CassieError> {
        cassie_sql::definition_guard::index(
            metadata.definition_semantics_version,
            &metadata.expressions,
            metadata.predicate.as_deref(),
        )?;
        let mut metadata = metadata.clone();
        metadata.collection = self.canonical_collection_name(&metadata.collection);
        self.ensure_no_pending_index_cleanup(&metadata.collection, &metadata.name)?;
        self.require_index_definition_version(metadata.definition_semantics_version)?;
        let relation_id = self.index_publication_relation_id(&metadata.collection)?;
        let existing = self.get_index(&metadata.collection, &metadata.name)?;
        if metadata.kind == crate::catalog::IndexKind::Scalar {
            let schema = self.row_schema(&metadata.collection)?;
            if metadata.unique {
                if let Some(existing) = existing.as_ref() {
                    self.require_current_jsonb_unique_index(existing, &schema)?;
                }
                self.configure_jsonb_unique_index(&mut metadata, &schema)?;
            }
            let columns = metadata.normalized_fields();
            self.require_typed_keys_of(&schema, columns.iter().map(String::as_str))?;
        }
        let storage_id = if let Some(existing) = existing.as_ref() {
            existing.storage_id().ok_or_else(|| {
                CassieError::Parse("index metadata is missing its storage id".to_string())
            })?
        } else {
            self.allocate_object_id()?
        };
        metadata.set_storage_ids(relation_id, storage_id);
        if metadata.jsonb_key_version() == Some("1") {
            metadata
                .set_reservation_generation(storage_id)
                .map_err(CassieError::Parse)?;
        }
        Ok(metadata)
    }

    pub(in crate::adapter) fn index_publication_relation_id(
        &self,
        collection: &str,
    ) -> Result<u64, CassieError> {
        let id = self
            .collection_metadata(collection)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_owned()))?
            .storage_id;
        if id == 0 {
            return Err(CassieError::Unsupported(format!(
                "index publication requires a persisted relation identity for '{collection}'"
            )));
        }
        Ok(id)
    }
}

#[cfg(test)]
#[path = "index_lifecycle_tests.rs"]
mod tests;

#[cfg(any(test, feature = "storage-test-hooks"))]
mod journal_observation {
    type Observer = Box<dyn FnOnce()>;

    thread_local! {
        static NEXT: std::cell::RefCell<Option<Observer>> = const {
            std::cell::RefCell::new(None)
        };
    }

    pub(super) fn after_journal_check() {
        if let Some(observer) = NEXT.with(|slot| slot.borrow_mut().take()) {
            observer();
        }
    }

    #[cfg(feature = "storage-test-hooks")]
    pub(super) fn observe(observer: impl FnOnce() + 'static) {
        NEXT.with(|slot| {
            assert!(
                slot.borrow_mut().replace(Box::new(observer)).is_none(),
                "index journal observers must not nest"
            );
        });
    }
}

#[cfg(feature = "storage-test-hooks")]
impl Midge {
    /// Observes the current thread's next index publication after journal validation.
    ///
    /// # Panics
    /// Panics when another observer is armed on this thread.
    #[doc(hidden)]
    pub fn observe_next_index_journal_check_for_test(observer: impl FnOnce() + 'static) {
        journal_observation::observe(observer);
    }

    /// Reports whether a named index has a prepared publication record.
    ///
    /// # Errors
    /// Returns a storage error when the journal cannot be read.
    #[doc(hidden)]
    pub fn has_prepared_index_publication_for_test(
        &self,
        collection: &str,
        index: &str,
    ) -> Result<bool, CassieError> {
        self.has_prepared_index_publication(collection, index)
    }
}

#[cfg(test)]
#[path = "index_isolation_tests.rs"]
mod isolation_tests;
