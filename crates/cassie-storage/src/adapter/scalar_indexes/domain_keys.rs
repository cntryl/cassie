//! Index and uniqueness keys of columns whose domain is over a number type.
//!
//! Layouts before v6 keyed these columns by their stored text, so equal numbers
//! such as `1` and `1.0` had different keys. They now key as their base type.

use std::collections::HashMap;

use cassie_core::types::{extended::ExtendedType, DataType};

use super::{
    scalar_expression_evaluator, scalar_index_canonical_payload, unique_index_violation,
    CassieError, IndexMeta, Midge, RowDecode, RowSchema,
};
use crate::adapter::{key_encoding, unique_keys::constraint_key_value};

pub(super) type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// Whether a domain over `base` was keyed differently before layout v6.
pub(in crate::adapter) fn base_keys_by_number(base: &DataType) -> bool {
    matches!(
        base.flattened(),
        DataType::Float | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
    )
}

fn is_number_domain(data_type: &DataType) -> bool {
    matches!(data_type, DataType::Domain(_)) && base_keys_by_number(data_type)
}

fn has_number_domain(row_schema: &RowSchema) -> bool {
    row_schema
        .fields
        .iter()
        .any(|field| !field.retired && is_number_domain(&field.data_type))
}

impl Midge {
    /// Rewrites the keys of number-domain columns written before layout v6.
    ///
    /// Each table is one transaction and a repeated run writes the same keys,
    /// so an interrupted upgrade restarts safely.
    ///
    /// # Errors
    ///
    /// Returns an error when a unique column holds two spellings of one number,
    /// or storage cannot be read or written. The layout is then not raised, so
    /// the previous Cassie version still opens the data.
    pub fn upgrade_domain_index_keys(&self) -> Result<(), CassieError> {
        if self.has_domain_index_key_layout()?
            || !self
                .list_domain_types()?
                .iter()
                .any(|domain| base_keys_by_number(&domain.base))
        {
            return Ok(());
        }
        self.rekey_number_domains(&self.database_names())?;
        self.require_domain_index_key_layout()
    }

    /// Finds the tables with a number domain, and refuses equal numbers in a
    /// unique column. Nothing changes.
    ///
    /// # Errors
    ///
    /// Returns the constraint that equal numbers violate, or a storage error.
    pub(super) fn check_number_domain_keys(
        &self,
        databases: &[String],
    ) -> Result<Vec<(String, RowSchema)>, CassieError> {
        let mut collections = Vec::new();
        for database in databases {
            let tx = self.begin_database_readonly_tx(database)?;
            collections.append(&mut Self::load_collections(&tx)?);
        }
        let mut affected = Vec::new();
        for collection in collections {
            let row_schema = self.row_schema(&collection)?;
            if has_number_domain(&row_schema) {
                affected.push((collection, row_schema));
            }
        }
        for (collection, row_schema) in &affected {
            self.rebuilt_index_entries(collection, row_schema, is_number_domain, |_| true)
                .map_err(upgrade_conflict)?;
        }
        Ok(affected)
    }

    /// Returns whether any table has a number domain.
    pub(super) fn rekey_number_domains(&self, databases: &[String]) -> Result<bool, CassieError> {
        // Report every conflict before any table changes.
        let affected = self.check_number_domain_keys(databases)?;
        for (collection, row_schema) in &affected {
            self.with_collection_write_gates(std::slice::from_ref(collection), || {
                self.rewrite_domain_index_keys(collection, row_schema)
            })?;
        }
        Ok(!affected.is_empty())
    }

    fn rewrite_domain_index_keys(
        &self,
        collection: &str,
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        let (prefixes, entries) =
            self.rebuilt_index_entries(collection, row_schema, is_number_domain, |_| true)?;
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        for prefix in prefixes {
            Self::delete_keys_with_prefix(&mut tx, prefix)?;
        }
        for (key, value) in entries {
            tx.put(key, value, None).map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// The key ranges to clear and the entries that replace them, for the unique
    /// constraints on columns whose type is `rekeyed` and the `selected` indexes.
    ///
    /// # Errors
    ///
    /// Returns a unique violation when two rows have the same key.
    pub(super) fn rebuilt_index_entries(
        &self,
        collection: &str,
        row_schema: &RowSchema,
        rekeyed: fn(&DataType) -> bool,
        selected: impl Fn(&IndexMeta) -> bool,
    ) -> Result<(Vec<Vec<u8>>, Entries), CassieError> {
        let hooks = self.value_hooks();
        let constraints = self.load_constraints(collection)?;
        let constraints = constraints
            .iter()
            .filter(|constraint| {
                crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
                    && row_schema
                        .active_field(&constraint.field)
                        .is_some_and(|field| rekeyed(&field.data_type))
            })
            .collect::<Vec<_>>();
        let mut indexes = Vec::new();
        for index in self.list_indexes()? {
            // A legacy JSONB index keeps its keys until REINDEX replaces them.
            if index.collection == collection
                && selected(&index)
                && Self::scalar_index_supports_storage(&index)
                && !self.legacy_jsonb_unique_index(&index, row_schema)?
            {
                indexes.push(index);
            }
        }

        let mut prefixes = Vec::new();
        for constraint in &constraints {
            prefixes.push(Self::unique_constraint_reservation_field_prefix(
                collection,
                &constraint.field,
            ));
        }
        for index in &indexes {
            let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
            prefixes.push(Self::scalar_index_data_prefix(relation_id, index_id));
            if index.unique {
                prefixes.push(key_encoding::unique_index_reservation_prefix_for(
                    collection,
                    index
                        .reservation_identity_details()
                        .map_err(CassieError::Parse)?,
                ));
            }
        }

        let mut entries = Vec::new();
        let mut owners = HashMap::<Vec<u8>, String>::new();
        for row in self.scan_rows_for_rebuild(collection, RowDecode::Full)? {
            let payload = scalar_index_canonical_payload(row_schema, &row.payload);
            for constraint in &constraints {
                let Some(value) = constraint_key_value(constraint, row_schema, &payload) else {
                    continue;
                };
                let key = key_encoding::unique_constraint_reservation_key(
                    collection,
                    &constraint.field,
                    &value,
                )?;
                if owners.insert(key, row.id.clone()).is_some() {
                    return Err(CassieError::UniqueViolation {
                        table: collection.to_owned(),
                        column: constraint.field.clone(),
                        constraint: constraint.unique_constraint_name(collection),
                        detail: None,
                    });
                }
            }
            for index in &indexes {
                if index.unique
                    && Self::payload_matches_scalar_index_predicate(
                        index,
                        &payload,
                        row_schema,
                        hooks.evaluate_scalar_predicate,
                    )?
                {
                    let evaluator = scalar_expression_evaluator(&index.name, &hooks);
                    if let Some(values) =
                        Self::scalar_index_key_values(index, &payload, row_schema, &evaluator)?
                    {
                        let key = key_encoding::unique_index_reservation_key_for(
                            collection,
                            index
                                .reservation_identity_details()
                                .map_err(CassieError::Parse)?,
                            &values,
                        )?;
                        if owners.insert(key, row.id.clone()).is_some() {
                            return Err(unique_index_violation(index, collection));
                        }
                    }
                }
                entries.extend(Self::scalar_index_entry(
                    index, &row.id, &payload, row_schema, &hooks,
                )?);
            }
        }
        entries.extend(
            owners
                .into_iter()
                .map(|(key, owner)| (key, owner.into_bytes())),
        );
        Ok((prefixes, entries))
    }
}

fn upgrade_conflict(error: CassieError) -> CassieError {
    equal_values_conflict(
        error,
        "equal numbers written differently, such as 1 and 1.0",
    )
}

/// Names the constraint that `equal_values` keep from being upgraded.
pub(super) fn equal_values_conflict(error: CassieError, equal_values: &str) -> CassieError {
    let CassieError::UniqueViolation {
        table,
        column,
        constraint,
        ..
    } = &error
    else {
        return error;
    };
    CassieError::StorageBootstrap(format!(
        "cannot upgrade the index keys of {table}: unique constraint {constraint} on {column} holds {equal_values}; remove the duplicate rows with the previous Cassie version, then upgrade"
    ))
}

#[cfg(test)]
#[path = "domain_keys_tests.rs"]
mod tests;
