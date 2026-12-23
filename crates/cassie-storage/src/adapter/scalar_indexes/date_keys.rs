//! Index and uniqueness keys of date and timestamp columns.
//!
//! Layouts before v7 keyed these columns by their text, which sorts by time only
//! for the years 1 to 9999. Dates of other years now have a key of their own.

use cassie_core::types::extended::index_key::{date_index_carrier_text, is_keyed_by_date};

use super::typed_keys::keys_typed_text;
use super::{
    scalar_expression_evaluator, scalar_index_canonical_payload, CassieError, IndexMeta, Midge,
    RowDecode, RowSchema,
};
use crate::adapter::databases::staged_scope::with_staged_database;
use crate::adapter::{key_encoding, unique_keys::constraint_key_value, StagedDatabaseFamily};
use crate::catalog::FieldConstraint;

/// The keys one transaction of the upgrade replaces.
const REKEYED_PER_TRANSACTION: usize = 1000;

/// An entry stored under the key of an earlier layout, and its present key.
struct Rekeyed {
    earlier: Vec<u8>,
    present: Vec<u8>,
    value: Vec<u8>,
}

fn keys_a_date(row_schema: &RowSchema, column: &str) -> bool {
    row_schema
        .active_field(column)
        .is_some_and(|field| is_keyed_by_date(&field.data_type))
}

/// `values` as an earlier layout keyed them, when that differs.
fn earlier_key_values(
    row_schema: &RowSchema,
    columns: &[String],
    values: &[serde_json::Value],
) -> Option<Vec<serde_json::Value>> {
    let mut earlier = None;
    for (position, column) in columns.iter().enumerate() {
        if !keys_a_date(row_schema, column) {
            continue;
        }
        if let Some(text) = values.get(position).and_then(date_index_carrier_text) {
            earlier.get_or_insert_with(|| values.to_vec())[position] = text;
        }
    }
    earlier
}

impl Midge {
    /// Dates and typed text keyed by `columns` need a reader that knows their
    /// key form.
    pub(in crate::adapter) fn require_typed_keys_of<'a>(
        &self,
        row_schema: &RowSchema,
        columns: impl Iterator<Item = &'a str>,
    ) -> Result<(), CassieError> {
        let mut dated = false;
        for column in columns {
            if keys_typed_text(row_schema, column) {
                return self.require_typed_index_key_layout();
            }
            dated |= keys_a_date(row_schema, column);
        }
        if dated {
            self.require_date_index_key_layout()?;
        }
        Ok(())
    }

    pub(in crate::adapter) fn require_typed_keys_of_constraints<A>(
        &self,
        row_schema: &RowSchema,
        constraints: &[FieldConstraint<A>],
    ) -> Result<(), CassieError> {
        let unique = constraints
            .iter()
            .filter(|constraint| constraint.unique || constraint.primary_key);
        self.require_typed_keys_of(row_schema, unique.map(|constraint| &*constraint.field))
    }

    /// Rewrites the keys of dates that layouts before v7 kept out of order.
    ///
    /// A repeated run finds the entries that are left, so an interrupted
    /// upgrade restarts safely.
    ///
    /// # Errors
    ///
    /// Returns an error when storage cannot be read or written. The layout is
    /// then not raised.
    pub fn upgrade_date_index_keys(&self) -> Result<(), CassieError> {
        if self.has_date_index_key_layout()? {
            return Ok(());
        }
        if self.rekey_dates(&self.database_names())? {
            self.require_date_index_key_layout()?;
        }
        Ok(())
    }

    /// Rewrites the index keys of a database restored from an image that was
    /// taken at the layout `image_layout`, while nothing else can see it.
    ///
    /// # Errors
    ///
    /// Returns the errors of the upgrades it runs. The caller then discards the
    /// staged database.
    pub fn upgrade_staged_index_keys(
        &self,
        staged: &StagedDatabaseFamily,
        image_layout: &str,
    ) -> Result<(), CassieError> {
        with_staged_database(staged, || {
            let database = [staged.metadata.name.clone()];
            let typed_text = !Self::keys_typed_text_as_stored(image_layout);
            // Refuse equal values before another upgrade raises the layout.
            if typed_text {
                self.check_typed_text_keys(&database)?;
            }
            if !Self::keys_domains_by_number(image_layout)
                && self.rekey_number_domains(&database)?
            {
                self.require_domain_index_key_layout()?;
            }
            if !Self::keys_dates_by_time(image_layout) && self.rekey_dates(&database)? {
                self.require_date_index_key_layout()?;
            }
            if typed_text && self.rekey_typed_text(&database)? {
                self.require_typed_index_key_layout()?;
            }
            Ok(())
        })
    }

    /// Returns whether any index or unique constraint is keyed by a date.
    fn rekey_dates(&self, databases: &[String]) -> Result<bool, CassieError> {
        let indexes = self.list_indexes()?;
        let mut found = false;
        for database in databases {
            let tx = self.begin_database_readonly_tx(database)?;
            for collection in Self::load_collections(&tx)? {
                let indexes = indexes
                    .iter()
                    .filter(|index| index.collection == collection)
                    .collect::<Vec<_>>();
                found |= self
                    .with_collection_write_gates(std::slice::from_ref(&collection), || {
                        self.rekey_dates_of_collection(&collection, &indexes)
                    })?;
            }
        }
        Ok(found)
    }

    fn rekey_dates_of_collection(
        &self,
        collection: &str,
        indexes: &[&IndexMeta],
    ) -> Result<bool, CassieError> {
        let row_schema = self.row_schema(collection)?;
        let constraints = self.load_constraints(collection)?;
        let constraints = constraints
            .iter()
            .filter(|constraint| {
                keys_a_date(&row_schema, &constraint.field)
                    && crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
            })
            .collect::<Vec<_>>();
        let mut dated = Vec::new();
        for index in indexes {
            if Self::scalar_index_supports_storage(index)
                && index
                    .normalized_fields()
                    .iter()
                    .any(|column| keys_a_date(&row_schema, column))
                && !self.legacy_jsonb_unique_index(index, &row_schema)?
            {
                dated.push(*index);
            }
        }
        if constraints.is_empty() && dated.is_empty() {
            return Ok(false);
        }

        let mut rekeyed = Vec::new();
        for row in self.scan_rows_for_rebuild(collection, RowDecode::Full)? {
            let payload = scalar_index_canonical_payload(&row_schema, &row.payload);
            for constraint in &constraints {
                let Some(value) = constraint_key_value(constraint, &row_schema, &payload) else {
                    continue;
                };
                let Some(earlier) = date_index_carrier_text(&value) else {
                    continue;
                };
                let key = |value| {
                    key_encoding::unique_constraint_reservation_key(
                        collection,
                        &constraint.field,
                        value,
                    )
                };
                rekeyed.push(Rekeyed {
                    earlier: key(&earlier)?,
                    present: key(&value)?,
                    value: row.id.as_bytes().to_vec(),
                });
            }
            for index in &dated {
                self.rekey_index_row(index, &row.id, &payload, &row_schema, &mut rekeyed)?;
            }
        }
        for batch in rekeyed.chunks(REKEYED_PER_TRANSACTION) {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for entry in batch {
                tx.delete(entry.earlier.clone())
                    .map_err(CassieError::from)?;
                tx.put(entry.present.clone(), entry.value.clone(), None)
                    .map_err(CassieError::from)?;
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
        }
        Ok(true)
    }

    fn rekey_index_row(
        &self,
        index: &IndexMeta,
        id: &str,
        payload: &serde_json::Value,
        row_schema: &RowSchema,
        rekeyed: &mut Vec<Rekeyed>,
    ) -> Result<(), CassieError> {
        let hooks = self.value_hooks();
        let evaluator = scalar_expression_evaluator(&index.name, &hooks);
        let Some((present, value)) =
            Self::scalar_index_entry(index, id, payload, row_schema, &hooks)?
        else {
            return Ok(());
        };
        let Some(values) = Self::scalar_index_key_values(index, payload, row_schema, &evaluator)?
        else {
            return Ok(());
        };
        let Some(earlier) = earlier_key_values(row_schema, &index.normalized_fields(), &values)
        else {
            return Ok(());
        };
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        rekeyed.push(Rekeyed {
            earlier: key_encoding::scalar_index_entry_key(relation_id, index_id, &earlier, id)?,
            present,
            value,
        });
        if index.unique {
            let key = |values: &[serde_json::Value]| {
                key_encoding::unique_index_reservation_key_for(
                    &index.collection,
                    index
                        .reservation_identity_details()
                        .map_err(CassieError::Parse)?,
                    values,
                )
            };
            rekeyed.push(Rekeyed {
                earlier: key(&earlier)?,
                present: key(&values)?,
                value: id.as_bytes().to_vec(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "date_keys_tests.rs"]
mod tests;
