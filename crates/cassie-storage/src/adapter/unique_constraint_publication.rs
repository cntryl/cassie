use serde::{Deserialize, Serialize};

use super::{key_encoding, CassieError, FieldConstraint, Midge, RowDecode};

const UNIQUE_BACKFILL_BATCH_SIZE: usize = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
struct PendingUniqueConstraintPublication<A = ()> {
    collection: String,
    constraints: Vec<FieldConstraint<A>>,
    fields: Vec<FieldConstraint<A>>,
}

impl Midge {
    /// Saves constraints and backfills reservations for newly unique fields before publishing them.
    ///
    /// # Errors
    ///
    /// Returns an error if existing rows violate uniqueness or storage work fails.
    pub fn save_constraints_with_unique_reservations<A: Clone>(
        &self,
        collection: &str,
        constraints: &[FieldConstraint<A>],
    ) -> Result<(), CassieError> {
        self.require_constraint_definitions(constraints)?;
        let collection = self.canonical_collection_name(collection);
        self.with_collection_write_gates(std::slice::from_ref(&collection), || {
            self.require_typed_keys_of_constraints(&self.row_schema(&collection)?, constraints)?;
            self.prepare_unique_constraint_publication(&collection, constraints)
        })
    }

    /// Removes what a publication that its statement could not finish left for
    /// `collection`, so that no later start finishes it: the reservations of its
    /// newly unique fields and the record. The write gate of the collection is
    /// held. Neither the deadline nor the cancel request of the statement stops
    /// this.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read or storage cannot remove it.
    pub fn discard_failed_unique_constraint_publication(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let _cleanup = super::NativePublicationControlScope::terminal_completion();
        let _fresh_reads = super::NativeStatementReadScope::enter(None, None);
        let collection = self.canonical_collection_name(collection);
        let record = key_encoding::unique_constraint_publication_key(&collection);
        // The commit that saves the constraints removes the record.
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let Some(raw) = tx.get(&record).map_err(CassieError::from)? else {
            return Ok(());
        };
        drop(tx);
        let publication = serde_json::from_slice::<PendingUniqueConstraintPublication>(&raw)?;
        for constraint in &publication.fields {
            let prefix = key_encoding::unique_constraint_reservation_field_prefix(
                &collection,
                &constraint.field,
            );
            self.delete_data_keys_with_prefix_in_batches(&collection, &prefix)?;
        }
        self.discard_unique_constraint_publication(&collection)
    }

    /// Replays durable unique-constraint backfills before the database begins serving writes.
    ///
    /// # Errors
    ///
    /// Returns an error when a pending publication is invalid or cannot be completed.
    pub fn replay_pending_unique_constraint_publications(&self) -> Result<(), CassieError> {
        let entries =
            self.scan_database_families(&key_encoding::unique_constraint_publication_prefix())?;
        let pending = entries
            .into_iter()
            .map(|(_, raw)| {
                serde_json::from_slice::<PendingUniqueConstraintPublication>(&raw).map_err(
                    |error| {
                        CassieError::Parse(format!(
                            "invalid unique constraint publication: {error}"
                        ))
                    },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        for publication in pending {
            let collection = publication.collection.clone();
            let published = self
                .with_collection_write_gates(std::slice::from_ref(&collection), || {
                    self.publish_unique_constraint_publication(&publication)
                });
            match published {
                Err(
                    error @ (CassieError::UniqueViolation { .. }
                    | CassieError::CollectionNotFound(_)),
                ) => {
                    // Retrying cannot succeed: the table is gone or its rows violate
                    // the constraint, so the record would only block every restart.
                    self.discard_unique_constraint_publication(&collection)?;
                    tracing::warn!(
                        %collection,
                        %error,
                        "discarded a pending unique constraint publication that can no longer complete"
                    );
                }
                other => other?,
            }
        }
        Ok(())
    }

    fn discard_unique_constraint_publication(&self, collection: &str) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        tx.delete(key_encoding::unique_constraint_publication_key(collection))
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn prepare_unique_constraint_publication<A: Clone>(
        &self,
        collection: &str,
        constraints: &[FieldConstraint<A>],
    ) -> Result<(), CassieError> {
        let previous = cassie_sql::declarations::rebind_field_constraints::<A>(
            self.load_constraints(collection)?,
        );
        let mut fields = constraints
            .iter()
            .filter(|constraint| {
                crate::catalog::enforces_single_column_uniqueness(constraint, constraints)
                    && !previous.iter().any(|existing| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(
                            &existing.field,
                        ) == cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(
                            &constraint.field,
                        ) && crate::catalog::enforces_single_column_uniqueness(existing, &previous)
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            let row_schema = self.row_schema(collection)?;
            let is_jsonb = |constraint: &FieldConstraint<A>| {
                super::scalar_indexes::is_jsonb_field(&row_schema, &constraint.field)
            };
            if fields.iter().any(is_jsonb) {
                let indexes = self.list_indexes()?;
                fields.retain(|constraint| {
                    !is_jsonb(constraint) || !indexes.iter().any(|index| {
                        index.collection == collection && index.backs_exact_jsonb_field(
                            &constraint.field,
                            constraint.unique_null_policy == cassie_core::catalog::declarations::UniqueNullPolicy::NotDistinct,
                        )
                    })
                });
            }
        }
        if fields.is_empty() {
            return self.save_constraints_metadata(collection, constraints);
        }

        let publication = PendingUniqueConstraintPublication {
            collection: collection.to_string(),
            constraints: constraints.to_vec(),
            fields,
        };
        self.validate_unique_constraint_rows(&publication)?;
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        tx.put(
            key_encoding::unique_constraint_publication_key(collection),
            serde_json::to_vec(&publication)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        self.publish_unique_constraint_publication(&publication)
    }

    fn publish_unique_constraint_publication<A>(
        &self,
        publication: &PendingUniqueConstraintPublication<A>,
    ) -> Result<(), CassieError> {
        self.validate_unique_constraint_rows(publication)?;
        let row_schema = self.row_schema(&publication.collection)?;
        let rows = self.scan_rows_for_rebuild(&publication.collection, RowDecode::Full)?;
        for batch in rows.chunks(UNIQUE_BACKFILL_BATCH_SIZE) {
            let mut tx = self.begin_data_rw_tx_for(&publication.collection)?;
            for row in batch {
                for constraint in &publication.fields {
                    let Some(value) = super::unique_keys::constraint_key_value(
                        constraint,
                        &row_schema,
                        &row.payload,
                    ) else {
                        continue;
                    };
                    let key = key_encoding::unique_constraint_reservation_key(
                        &publication.collection,
                        &constraint.field,
                        &value,
                    )?;
                    tx.put(key, row.id.as_bytes().to_vec(), None)
                        .map_err(CassieError::from)?;
                }
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
        }
        #[cfg(any(test, feature = "storage-test-hooks"))]
        publication_observation::after_backfill()?;

        let mut tx = self.begin_data_rw_tx_for(&publication.collection)?;
        tx.put(
            Self::constraints_key(&publication.collection),
            serde_json::to_vec(&publication.constraints)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.delete(key_encoding::unique_constraint_publication_key(
            &publication.collection,
        ))
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        #[cfg(any(test, feature = "storage-test-hooks"))]
        publication_observation::after_save();
        Ok(())
    }

    fn validate_unique_constraint_rows<A>(
        &self,
        publication: &PendingUniqueConstraintPublication<A>,
    ) -> Result<(), CassieError> {
        let rows = self.scan_rows_for_rebuild(&publication.collection, RowDecode::Full)?;
        let row_schema = self.row_schema(&publication.collection)?;
        for constraint in &publication.fields {
            let mut owners = std::collections::HashMap::<Vec<u8>, &str>::new();
            for row in &rows {
                let Some(value) =
                    super::unique_keys::constraint_key_value(constraint, &row_schema, &row.payload)
                else {
                    continue;
                };
                let key = key_encoding::unique_constraint_reservation_key(
                    &publication.collection,
                    &constraint.field,
                    &value,
                )?;
                if owners.insert(key, &row.id).is_some() {
                    return Err(CassieError::UniqueViolation {
                        table: publication.collection.clone(),
                        column: constraint.field.clone(),
                        constraint: constraint.unique_constraint_name(&publication.collection),
                        detail: None,
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(feature = "storage-test-hooks")]
impl Midge {
    /// Writes a prepared uniqueness record for startup recovery fixtures.
    ///
    /// # Errors
    /// Returns an error if the record cannot be encoded or persisted.
    #[doc(hidden)]
    pub fn seed_pending_unique_constraint_publication(
        &self,
        collection: &str,
        constraints: Vec<FieldConstraint>,
        fields: Vec<FieldConstraint>,
    ) -> Result<(), CassieError> {
        let publication = PendingUniqueConstraintPublication {
            collection: collection.to_owned(),
            constraints,
            fields,
        };
        let raw = serde_json::to_vec(&publication)?;
        self.raw_put(
            super::StorageFamily::Data,
            &key_encoding::unique_constraint_publication_key(collection),
            &raw,
        )
    }

    /// Runs `observer` once, after the next publication on this thread has
    /// reserved the values of its rows. An error of it ends the publication.
    #[doc(hidden)]
    pub fn observe_next_unique_backfill_for_test(
        observer: impl FnOnce() -> Result<(), CassieError> + 'static,
    ) {
        publication_observation::observe_backfill(Box::new(observer));
    }

    /// Runs `observer` once, after the next publication on this thread has
    /// saved its constraints.
    #[doc(hidden)]
    pub fn observe_next_unique_publication_for_test(observer: impl FnOnce() + 'static) {
        publication_observation::observe_save(Box::new(observer));
    }

    /// Returns the number of prepared uniqueness records in the test database.
    ///
    /// # Errors
    /// Returns an error when native storage cannot read the journal.
    #[doc(hidden)]
    pub fn pending_unique_constraint_publication_count(&self) -> Result<usize, CassieError> {
        self.raw_scan_prefix(
            super::StorageFamily::Data,
            &key_encoding::unique_constraint_publication_prefix(),
        )
        .map(|records| records.len())
    }
}

#[cfg(any(test, feature = "storage-test-hooks"))]
mod publication_observation {
    use super::CassieError;

    type Backfill = Box<dyn FnOnce() -> Result<(), CassieError>>;
    type Saved = Box<dyn FnOnce()>;

    thread_local! {
        static BACKFILL: std::cell::RefCell<Option<Backfill>> = const {
            std::cell::RefCell::new(None)
        };
        static SAVED: std::cell::RefCell<Option<Saved>> = const {
            std::cell::RefCell::new(None)
        };
    }

    #[cfg(feature = "storage-test-hooks")]
    pub(super) fn observe_backfill(observer: Backfill) {
        BACKFILL.with(|slot| *slot.borrow_mut() = Some(observer));
    }

    #[cfg(feature = "storage-test-hooks")]
    pub(super) fn observe_save(observer: Saved) {
        SAVED.with(|slot| *slot.borrow_mut() = Some(observer));
    }

    pub(super) fn after_backfill() -> Result<(), CassieError> {
        BACKFILL
            .with(|slot| slot.borrow_mut().take())
            .map_or(Ok(()), |observer| observer())
    }

    pub(super) fn after_save() {
        if let Some(observer) = SAVED.with(|slot| slot.borrow_mut().take()) {
            observer();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FieldConstraint, PendingUniqueConstraintPublication};

    const CANONICAL: &str = "postgres.public.unique_publication_recovery";

    #[test]
    fn should_preserve_pending_publication_bytes_for_non_serde_attachment_type() {
        // Arrange
        #[derive(Clone)]
        struct RuntimeAttachment;

        let mut storage_constraint = FieldConstraint::<()>::new("value");
        storage_constraint.unique = true;
        storage_constraint.unique_name = Some("value_unique".into());
        storage_constraint.check = Some(cassie_sql::declarations::ConstraintCheck {
            field: "value".into(),
            field_cast: None,
            value_cast: None,
            operator: cassie_sql::declarations::ConstraintOperator::Eq,
            value: serde_json::Value::from(1),
            bound_expression: None,
        });
        let runtime_constraint =
            cassie_sql::declarations::FieldConstraint::<RuntimeAttachment>::new("value");
        let mut runtime_constraint = runtime_constraint;
        runtime_constraint.unique = true;
        runtime_constraint.unique_name = Some("value_unique".into());
        runtime_constraint.check = Some(cassie_sql::declarations::ConstraintCheck {
            field: "value".into(),
            field_cast: None,
            value_cast: None,
            operator: cassie_sql::declarations::ConstraintOperator::Eq,
            value: serde_json::Value::from(1),
            bound_expression: None,
        });

        let storage_publication = PendingUniqueConstraintPublication {
            collection: CANONICAL.into(),
            constraints: vec![storage_constraint.clone()],
            fields: vec![storage_constraint],
        };
        let runtime_publication = PendingUniqueConstraintPublication {
            collection: CANONICAL.into(),
            constraints: vec![runtime_constraint.clone()],
            fields: vec![runtime_constraint],
        };

        // Act
        let storage_bytes = serde_json::to_vec(&storage_publication).unwrap();
        let runtime_bytes = serde_json::to_vec(&runtime_publication).unwrap();

        // Assert
        assert_eq!(runtime_bytes, storage_bytes);
    }
}
