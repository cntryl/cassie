use super::super::scalar_indexes::{scalar_expression_evaluator, unique_index_violation};
use super::super::StorageValueHooks;
use super::{
    key_encoding, CassieError, DocumentWriteBatchContext, FieldConstraint, IndexMeta, Midge,
    PreparedWrite, RowSchema,
};
use cassie_core::{catalog::declarations::UniqueNullPolicy, types::DataType};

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

        for write in prepared {
            let existing = Self::existing_document_state_for_prepared_write(
                tx, collection, context, write.id,
            )?;
            Self::sync_unique_reservations_for_document(
                tx,
                collection,
                context,
                write.id,
                existing.payload.as_ref(),
                None,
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
        let mut stale_targets = Self::collect_unique_reservation_targets(
            collection,
            &context.unique_constraints,
            &context.unique_scalar_indexes,
            &context.row_schema,
            previous_payload,
            tx.value_hooks(),
        )?;
        let next_targets = Self::collect_unique_reservation_targets(
            collection,
            &context.unique_constraints,
            &context.unique_scalar_indexes,
            &context.row_schema,
            next_payload,
            tx.value_hooks(),
        )?;

        for (key, _descriptor) in stale_targets.drain(..) {
            if !Self::unique_reservation_targets_contains(&key, &next_targets) {
                let current_owner = tx.get(&key).map_err(CassieError::from)?;
                if current_owner.as_deref() == Some(owner) {
                    tx.delete(key).map_err(CassieError::from)?;
                }
            }
        }

        for (key, descriptor) in next_targets {
            if let Some(current_owner) = tx.get(&key).map_err(CassieError::from)? {
                if current_owner != owner {
                    return Err(match descriptor {
                        UniqueReservationDescriptor::UniqueConstraint {
                            table,
                            field,
                            constraint,
                        } => CassieError::UniqueViolation {
                            table,
                            column: field,
                            constraint,
                        },
                        UniqueReservationDescriptor::UniqueIndex(violation) => *violation,
                    });
                }
                continue;
            }
            tx.put(key, owner.to_vec(), None)
                .map_err(CassieError::from)?;
        }

        Ok(())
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
            let Some(value) = payload.get(&constraint.field) else {
                continue;
            };
            if value.is_null()
                && constraint.unique_null_policy != UniqueNullPolicy::NotDistinct
                && !row_schema.fields.iter().any(|field_meta| {
                    field_meta.name == constraint.field
                        && matches!(field_meta.data_type, DataType::Json | DataType::Jsonb)
                })
            {
                continue;
            }

            let key_value =
                crate::adapter::index_key_field_value(row_schema, &constraint.field, value);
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
