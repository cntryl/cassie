//! Proves FOREIGN KEY references through the parent's unique scalar index.
//!
//! The referential scan reads the latest committed rows of the referenced
//! table plus the session's staged changes. A unique scalar index answers the
//! same question with one exact read: its published reservation names the
//! committed row holding the key, and the session's staged changes then
//! confirm, retract or add an owner, as they do for uniqueness checks.

use std::collections::BTreeMap;

use cassie_storage::row_blob::RowSchema;

use super::document_uniqueness::{has_conflicting_owner, published_owner, PublishedOwner};
use super::foreign_key_checks::column_value_key;
use super::transaction_unique_waits::is_jsonb_constraint_field;
use super::{Cassie, CassieSession};
use crate::catalog::{IndexKind, IndexMeta};
use crate::midge::scalar_expression;
use cassie_catalog::CollectionSchema;
use cassie_runtime::CassieError;

/// The unique index whose whole key is one referenced column.
struct KeyIndex {
    index: IndexMeta,
    row_schema: RowSchema,
    schema: Option<CollectionSchema>,
}

/// Exact reference lookups for one validation. Each referenced
/// (table, column) resolves its index once.
pub(super) struct ReferenceLookups<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    indexes: BTreeMap<(&'a str, &'a str), Option<KeyIndex>>,
}

impl<'a> ReferenceLookups<'a> {
    pub(super) fn new(cassie: &'a Cassie, session: Option<&'a CassieSession>) -> Self {
        Self {
            cassie,
            session,
            indexes: BTreeMap::new(),
        }
    }

    /// Whether `table` holds `value`, already in the stored form of `column`.
    /// `None` when no unique index can answer, so the caller scans.
    pub(super) fn holds(
        &mut self,
        table: &'a str,
        column: &'a str,
        value: &serde_json::Value,
    ) -> Result<Option<bool>, CassieError> {
        let cassie = self.cassie;
        let key_index = match self.indexes.entry((table, column)) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(key_index(cassie, table, column)?)
            }
        };
        let Some(KeyIndex {
            index,
            row_schema,
            schema,
        }) = key_index
        else {
            return Ok(None);
        };
        let candidate = serde_json::Value::Object(serde_json::Map::from_iter([(
            column.to_owned(),
            value.clone(),
        )]));
        let Some(key) = scalar_expression::key_values(index, &candidate, row_schema)? else {
            return Ok(None);
        };
        let owner = published_owner(cassie, table, index, &key)?;
        if matches!(owner, PublishedOwner::Unavailable) {
            return Ok(None);
        }
        let expected = column_value_key(schema.as_ref(), column, value);
        has_conflicting_owner(cassie, self.session, table, owner, None, |row| {
            Ok(row
                .get(column)
                .is_some_and(|held| column_value_key(schema.as_ref(), column, held) == expected))
        })
        .map(Some)
    }
}

fn key_index(cassie: &Cassie, table: &str, column: &str) -> Result<Option<KeyIndex>, CassieError> {
    let schema = cassie.catalog.get_schema(table);
    if is_jsonb_constraint_field(schema.as_ref(), column) {
        return Ok(None);
    }
    let Some(index) = cassie
        .catalog
        .list_indexes(table)
        .into_iter()
        .find(|index| {
            index.unique
                && index.kind == IndexKind::Scalar
                && index.predicate.is_none()
                && index.normalized_expressions().is_empty()
                && matches!(index.normalized_fields().as_slice(), [field] if field == column)
        })
    else {
        return Ok(None);
    };
    Ok(Some(KeyIndex {
        index,
        row_schema: cassie.midge.row_schema(table)?,
        schema,
    }))
}

#[cfg(test)]
#[path = "foreign_key_lookup_tests.rs"]
mod foreign_key_lookup_tests;
