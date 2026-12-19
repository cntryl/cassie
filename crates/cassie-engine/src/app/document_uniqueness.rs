//! Reconcile committed unique reservation owners with the session's staged view.
use super::transaction_unique_waits::is_jsonb_constraint_field;
use super::{Cassie, CassieSession, FieldConstraint, TransactionRowChange};
use crate::catalog::CatalogQueryIndexes;
use crate::catalog::EngineIndexMetaExt;
use crate::catalog::{IndexKind, IndexMeta};
use crate::midge::scalar_expression;
use cassie_runtime::CassieError;

impl Cassie {
    pub(super) fn validate_uniques(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Map<String, serde_json::Value>,
        constraints: &[FieldConstraint],
        exclude_id: Option<&str>,
    ) -> Result<(), CassieError> {
        let schema = self.catalog.get_schema(collection);
        for constraint in constraints {
            if !crate::catalog::enforces_single_column_uniqueness(constraint, constraints) {
                continue;
            }
            if is_jsonb_constraint_field(schema.as_ref(), &constraint.field)
                && self.catalog.list_indexes(collection).iter().any(|index| {
                    index.backs_exact_jsonb_field(
                        &constraint.field,
                        constraint.unique_null_policy
                            == crate::catalog::UniqueNullPolicy::NotDistinct,
                    )
                })
            {
                continue;
            }
            let Some(value) = payload.get(&constraint.field) else {
                continue;
            };
            if constraint.unique_null_policy != crate::catalog::UniqueNullPolicy::NotDistinct
                && super::field_value_is_sql_null(Some(value), schema.as_ref(), &constraint.field)
            {
                continue;
            }
            // Only the materialized primary index proves an absent committed owner.
            // Plain UNIQUE constraints retain scan validation until #953 qualifies backing.
            let primary_index = constraint
                .primary_key
                .then(|| {
                    let generated_name = format!("{}_pkey", crate::catalog::local_name(collection));
                    self.catalog
                        .list_indexes(collection)
                        .into_iter()
                        .find(|index| {
                            index.unique
                                && index.kind == IndexKind::Scalar
                                && index.predicate.is_none()
                                && index.normalized_expressions().is_empty()
                                && index.normalized_fields().as_slice()
                                    == std::slice::from_ref(&constraint.field)
                                && if let Some(name) = constraint.primary_key_name.as_deref() {
                                    index.name == name
                                } else {
                                    crate::catalog::local_name(&index.name) == generated_name
                                }
                        })
                })
                .flatten();
            let conflict = if let Some(index) = primary_index {
                let owner = published_owner(self, collection, &index, std::slice::from_ref(value))?;
                has_conflicting_owner(self, session, collection, owner, exclude_id, |candidate| {
                    Ok(candidate.get(&constraint.field) == Some(value))
                })?
            } else {
                self.find_document_id_by_fields(
                    session,
                    collection,
                    &[(&constraint.field, value)],
                    exclude_id,
                )?
                .is_some()
            };
            if !conflict {
                continue;
            }
            let conflict_is_owned_by_waiting_transaction = session
                .map(|session| {
                    super::has_unique_wait_owner(
                        &self.catalog,
                        &self.midge,
                        session,
                        collection,
                        &constraint.field,
                        value,
                    )
                })
                .transpose()?
                .unwrap_or(false);
            if !conflict_is_owned_by_waiting_transaction {
                return Err(CassieError::UniqueViolation {
                    table: collection.to_owned(),
                    column: constraint.field.clone(),
                    constraint: constraint.unique_constraint_name(collection),
                });
            }
        }
        Ok(())
    }

    pub(super) fn validate_unique_indexes_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Value,
        exclude_id: Option<&str>,
        rechecked_field: Option<&str>,
    ) -> Result<(), CassieError> {
        payload.as_object().ok_or_else(|| {
            CassieError::InvalidVector("document payload must be a JSON object".to_owned())
        })?;
        let schema = self.catalog.get_schema(collection);
        let row_schema = self.midge.row_schema(collection)?;
        let constraints = self.catalog.get_constraints(collection);
        for index in self.catalog.list_indexes(collection) {
            if !index.unique
                || index.kind != IndexKind::Scalar
                || rechecked_field.is_some_and(|field| {
                    index.predicate.is_some()
                        || !index.normalized_expressions().is_empty()
                        || index.normalized_fields().as_slice() != [field]
                })
            {
                continue;
            }
            let stored;
            let index = if self.catalog.index_has_jsonb_keys(&index) {
                stored = self.midge.get_index(collection, &index.name)?;
                let index = stored.as_ref().unwrap_or(&index);
                if self.midge.legacy_jsonb_unique_index(index, &row_schema)? {
                    return Err(
                        cassie_storage::StorageError::LegacyJsonbIndex(index.name.clone()).into(),
                    );
                }
                index
            } else {
                &index
            };
            let fields = index.normalized_fields();
            let key_matches = |candidate: &serde_json::Value| -> Result<Option<Vec<serde_json::Value>>, CassieError> {
                if !scalar_expression::matches_predicate(index, candidate, &row_schema)?
                    || (!index.nulls_not_distinct()
                        && fields.iter().any(|field| {
                            super::field_value_is_sql_null(
                                candidate.get(field),
                                schema.as_ref(),
                                field,
                            )
                        }))
                {
                    return Ok(None);
                }
                scalar_expression::key_values(index, candidate, &row_schema)
            };
            let Some(key) = key_matches(payload)? else {
                continue;
            };
            let owner = published_owner(self, collection, index, &key)?;
            let conflict =
                has_conflicting_owner(self, session, collection, owner, exclude_id, |candidate| {
                    Ok(key_matches(candidate)?.as_deref() == Some(key.as_slice()))
                })?;
            if !conflict {
                continue;
            }
            let conflict_is_owned_by_waiting_constraint_transaction = session
                .map(|session| {
                    let [field] = fields.as_slice() else {
                        return Ok(false);
                    };
                    let [value] = key.as_slice() else {
                        return Ok(false);
                    };
                    let value = if is_jsonb_constraint_field(schema.as_ref(), field) {
                        let Some(value) = payload.get(field) else {
                            return Ok(false);
                        };
                        value
                    } else {
                        value
                    };
                    if index_backs_wait_constraint(index, collection, field, &constraints) {
                        super::has_unique_wait_owner(
                            &self.catalog,
                            &self.midge,
                            session,
                            collection,
                            field,
                            value,
                        )
                    } else {
                        Ok(false)
                    }
                })
                .transpose()?
                .unwrap_or(false);
            if !conflict_is_owned_by_waiting_constraint_transaction {
                return Err(index.unique_violation(collection));
            }
        }
        Ok(())
    }
}

fn index_backs_wait_constraint(
    index: &IndexMeta,
    collection: &str,
    field: &str,
    constraints: &[FieldConstraint],
) -> bool {
    if index.predicate.is_some() || !index.normalized_expressions().is_empty() {
        return false;
    }
    constraints.iter().any(|constraint| {
        let generated_primary_key_matches = constraint.primary_key
            && constraint.primary_key_name.is_none()
            && crate::catalog::local_name(&index.name)
                == format!("{}_pkey", crate::catalog::local_name(collection));
        constraint.field == field
            && crate::catalog::enforces_single_column_uniqueness(constraint, constraints)
            && (index.name == constraint.unique_constraint_name(collection)
                || constraint.constraint_index_name.as_deref() == Some(index.name.as_str())
                || generated_primary_key_matches)
    })
}

pub(super) enum PublishedOwner {
    Unavailable,
    Ready(Option<String>),
}

pub(super) fn published_owner(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    key: &[serde_json::Value],
) -> Result<PublishedOwner, CassieError> {
    let Some(stored) = cassie.midge.get_index(collection, &index.name)? else {
        return Ok(PublishedOwner::Unavailable);
    };
    if !stored.unique
        || stored.kind != IndexKind::Scalar
        || stored.nulls_not_distinct() != index.nulls_not_distinct()
        || stored.normalized_fields() != index.normalized_fields()
        || stored.normalized_expressions() != index.normalized_expressions()
        || stored.predicate != index.predicate
        || index
            .storage_id()
            .is_some_and(|identity| stored.storage_id() != Some(identity))
        || index
            .relation_id()
            .is_some_and(|identity| stored.relation_id() != Some(identity))
    {
        return Ok(PublishedOwner::Unavailable);
    }
    cassie
        .midge
        .unique_scalar_index_reservation_owner(collection, &stored, key)
        .map(PublishedOwner::Ready)
        .map_err(CassieError::from)
}

pub(super) fn has_conflicting_owner(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    committed_owner: PublishedOwner,
    exclude_id: Option<&str>,
    mut matches: impl FnMut(&serde_json::Value) -> Result<bool, CassieError>,
) -> Result<bool, CassieError> {
    let PublishedOwner::Ready(committed_owner) = committed_owner else {
        for document in cassie
            .scan_documents_batched_for_session(session, collection, 1024)?
            .into_iter()
            .flatten()
        {
            if exclude_id != Some(document.id.as_str()) && matches(&document.payload)? {
                return Ok(true);
            }
        }
        return Ok(false);
    };
    let snapshot = session.map(|session| session.staged_write_snapshot(collection));
    let changes = snapshot
        .as_ref()
        .map(super::StagedWriteSnapshot::ordered_changes);
    if let Some(owner) = committed_owner
        .as_deref()
        .filter(|owner| exclude_id != Some(*owner))
    {
        match changes.and_then(|changes| changes.get(owner)) {
            None => return Ok(true),
            Some(TransactionRowChange::Upsert(payload)) => {
                if matches(payload)? {
                    return Ok(true);
                }
            }
            Some(TransactionRowChange::Delete) => {}
        }
    }
    if let Some(changes) = changes {
        for (id, change) in changes {
            if exclude_id == Some(id.as_str()) {
                continue;
            }
            if let TransactionRowChange::Upsert(payload) = change {
                if matches(payload)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
