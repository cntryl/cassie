//! Transaction unique-key claims for multi-column upsert arbiters.
//!
//! A composite arbiter claims one key per candidate row. The key is the whole
//! tuple of arbiter column values, scoped to the backing unique index name, so
//! rows sharing only some columns never contend.

use std::collections::BTreeSet;

use crate::app::{CassieSession, TransactionRowChange, UniqueTransactionKey};
use crate::catalog::{Catalog, IndexKind, IndexMeta};
use cassie_storage::adapter::Midge;

/// The plain unique scalar index whose column set equals `fields`, if any.
///
/// Only multi-column indexes without predicates, expressions, or NULLS NOT
/// DISTINCT semantics qualify as claimable composite arbiters.
pub(crate) fn composite_arbiter_index(
    catalog: &Catalog,
    collection: &str,
    fields: &[String],
) -> Option<IndexMeta> {
    if fields.len() < 2 {
        return None;
    }
    let wanted = field_set(fields);
    if wanted.len() != fields.len() {
        return None;
    }
    catalog.list_indexes(collection).into_iter().find(|index| {
        let index_fields = index.normalized_fields();
        index.unique
            && index.kind == IndexKind::Scalar
            && index.predicate.is_none()
            && index.normalized_expressions().is_empty()
            && !index.nulls_not_distinct()
            && index_fields.len() == fields.len()
            && field_set(&index_fields) == wanted
    })
}

fn field_set(fields: &[String]) -> BTreeSet<String> {
    fields
        .iter()
        .map(|field| field.to_ascii_lowercase())
        .collect()
}

pub(crate) fn collect_composite_upsert_unique_keys<'a>(
    catalog: &Catalog,
    midge: &Midge,
    collection: &str,
    fields: &[String],
    payloads: impl IntoIterator<Item = &'a serde_json::Value>,
) -> BTreeSet<UniqueTransactionKey> {
    let Some(index) = composite_arbiter_index(catalog, collection, fields) else {
        return BTreeSet::new();
    };
    let schema = catalog.get_schema(collection);
    let relation = midge.canonical_collection_name(collection);
    let index_fields = index.normalized_fields();
    payloads
        .into_iter()
        .filter_map(|payload| {
            let mut tuple = Vec::with_capacity(index_fields.len());
            for field in &index_fields {
                let value = payload.get(field);
                if crate::app::field_value_is_sql_null(value, schema.as_ref(), field) {
                    return None;
                }
                tuple.push(value?.clone());
            }
            Some(UniqueTransactionKey {
                relation: relation.clone(),
                constraint: index.name.clone(),
                field: index_fields.join(","),
                value: serde_json::Value::Array(tuple).to_string(),
            })
        })
        .collect()
}

/// Composite arbiter keys of the rows this transaction has staged for
/// `collection`, used to retain claims for rows the statement actually wrote.
pub(crate) fn collect_written_composite_unique_keys(
    catalog: &Catalog,
    midge: &Midge,
    session: &CassieSession,
    collection: &str,
    fields: &[String],
) -> BTreeSet<UniqueTransactionKey> {
    let relation = midge.canonical_collection_name(collection);
    let writes = session.transaction_write_snapshot();
    let payloads = writes
        .iter()
        .filter(|(written, _)| midge.canonical_collection_name(written) == relation)
        .flat_map(|(_, changes)| changes.values())
        .filter_map(|change| match change {
            TransactionRowChange::Upsert(payload) => Some(payload),
            TransactionRowChange::Delete => None,
        });
    collect_composite_upsert_unique_keys(catalog, midge, collection, fields, payloads)
}
