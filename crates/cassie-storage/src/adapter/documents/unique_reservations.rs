use super::super::scalar_indexes::{scalar_expression_evaluator, unique_index_violation};
use super::super::{IndexMeta, StorageValueHooks};
use super::{
    key_encoding, prepare, CassieError, DocumentWriteBatchContext, ExistingRows, FieldConstraint,
    Midge, PreparedWrite, RowSchema,
};
use cassie_core::catalog::declarations::UniqueNullPolicy;

#[derive(Debug)]
enum UniqueReservationDescriptor {
    UniqueConstraint {
        table: String,
        field: String,
        constraint: String,
    },
    UniqueIndex(Box<CassieError>),
}

impl Midge {
    /// Frees the unique values that rows of a batch give up, so another row of
    /// the batch can take them. Values a row keeps stay reserved.
    pub(super) fn release_unique_reservations_for_batch<A>(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        context: &DocumentWriteBatchContext<A>,
        prepared: &[PreparedWrite<'_>],
    ) -> Result<(), CassieError> {
        if prepared.len() < 2
            || (context.unique_constraints.is_empty() && context.unique_scalar_indexes.is_empty())
        {
            return Ok(());
        }

        let mut existing_rows = ExistingRows::new();
        for (row, write) in prepared.iter().enumerate() {
            let rest = &prepared[row + 1..];
            let existing = existing_rows.next(tx, collection, context, write.id, rest)?;
            if existing.payload.is_none() {
                continue;
            }
            let open = write
                .payload
                .map(prepare::DocumentPayload::open)
                .transpose()?;
            let next = open
                .as_ref()
                .map(|open| prepare::prepare_index_payload(&context.row_schema, &open.value))
                .transpose()?;
            Self::release_stale_unique_reservations(
                tx,
                collection,
                context,
                write.id,
                existing.payload.as_ref(),
                next.as_ref().map(|next| next.payload.as_ref()),
            )?;
        }
        Ok(())
    }

    pub(super) fn sync_unique_reservations_for_document<A>(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        context: &DocumentWriteBatchContext<A>,
        id: &str,
        previous_payload: Option<&serde_json::Value>,
        next_payload: Option<&serde_json::Value>,
    ) -> Result<(), CassieError> {
        let owner = id.as_bytes();
        let next_targets = Self::release_stale_unique_reservations(
            tx,
            collection,
            context,
            id,
            previous_payload,
            next_payload,
        )?;

        for (key, descriptor) in next_targets {
            if let Some(current_owner) = tx.get(&key).map_err(CassieError::from)? {
                if current_owner != owner {
                    let mut violation = match descriptor {
                        UniqueReservationDescriptor::UniqueConstraint {
                            table,
                            field,
                            constraint,
                        } => CassieError::UniqueViolation {
                            table,
                            column: field,
                            constraint,
                            detail: None,
                        },
                        UniqueReservationDescriptor::UniqueIndex(violation) => *violation,
                    };
                    if let CassieError::UniqueViolation { column, detail, .. } = &mut violation {
                        *detail = next_payload
                            .and_then(|row| cassie_runtime::row_key_text(column, row))
                            .map(|key| format!("{key} already exists."));
                    }
                    return Err(violation);
                }
                continue;
            }
            tx.put(key, owner.to_vec(), None)
                .map_err(CassieError::from)?;
        }

        Ok(())
    }

    /// Frees what `previous_payload` reserved and `next_payload` does not, and
    /// returns what `next_payload` needs.
    fn release_stale_unique_reservations<A>(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        context: &DocumentWriteBatchContext<A>,
        id: &str,
        previous_payload: Option<&serde_json::Value>,
        next_payload: Option<&serde_json::Value>,
    ) -> Result<Vec<(Vec<u8>, UniqueReservationDescriptor)>, CassieError> {
        let [previous, next] = [previous_payload, next_payload].map(|payload| {
            Self::collect_unique_reservation_targets(
                collection,
                &context.unique_constraints,
                &context.unique_scalar_indexes,
                &context.row_schema,
                payload,
                tx.value_hooks(),
            )
        });
        let next = next?;
        for (key, _descriptor) in previous? {
            if Self::unique_reservation_targets_contains(&key, &next) {
                continue;
            }
            let holder = tx.get(&key).map_err(CassieError::from)?;
            if holder.as_deref() == Some(id.as_bytes()) {
                tx.delete(key).map_err(CassieError::from)?;
            }
        }
        Ok(next)
    }

    fn collect_unique_reservation_targets<A>(
        collection: &str,
        constraints: &[FieldConstraint<A>],
        unique_indexes: &[IndexMeta],
        row_schema: &RowSchema,
        payload: Option<&serde_json::Value>,
        hooks: &StorageValueHooks,
    ) -> Result<Vec<(Vec<u8>, UniqueReservationDescriptor)>, CassieError> {
        let Some(payload) = payload else {
            return Ok(Vec::new());
        };

        let mut targets = Vec::new();
        for constraint in constraints {
            // JSONB constraints are backed by a versioned scalar unique index.
            // The historical field reservation has no generation boundary.
            if super::super::scalar_indexes::is_jsonb_field(row_schema, &constraint.field)
                && unique_indexes.iter().any(|index| {
                    index.backs_exact_jsonb_field(
                        &constraint.field,
                        constraint.unique_null_policy == UniqueNullPolicy::NotDistinct,
                    )
                })
            {
                continue;
            }
            let Some(key_value) =
                crate::adapter::unique_keys::constraint_key_value(constraint, row_schema, payload)
            else {
                continue;
            };
            let key = key_encoding::unique_constraint_reservation_key(
                collection,
                &constraint.field,
                &key_value,
            )?;
            targets.push((
                key,
                UniqueReservationDescriptor::UniqueConstraint {
                    table: collection.to_string(),
                    field: constraint.field.clone(),
                    constraint: constraint.unique_constraint_name(collection),
                },
            ));
        }

        for index in unique_indexes {
            if !Self::payload_matches_scalar_index_predicate(
                index,
                payload,
                row_schema,
                hooks.evaluate_scalar_predicate,
            )? {
                continue;
            }
            let evaluator = scalar_expression_evaluator(&index.name, hooks);
            let Some(values) =
                Self::scalar_index_key_values(index, payload, row_schema, &evaluator)?
            else {
                continue;
            };
            let key = key_encoding::unique_index_reservation_key_for(
                collection,
                index
                    .reservation_identity_details()
                    .map_err(CassieError::Parse)?,
                &values,
            )?;
            targets.push((
                key,
                UniqueReservationDescriptor::UniqueIndex(Box::new(unique_index_violation(
                    index, collection,
                ))),
            ));
        }

        Ok(targets)
    }

    fn unique_reservation_targets_contains(
        candidate: &[u8],
        targets: &[(Vec<u8>, UniqueReservationDescriptor)],
    ) -> bool {
        targets.iter().any(|(key, _)| key == candidate)
    }
}

#[cfg(test)]
#[path = "unique_reservations_tests.rs"]
mod tests;
