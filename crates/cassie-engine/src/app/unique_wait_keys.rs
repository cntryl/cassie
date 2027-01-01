//! The unique keys that transactions claim, so that a second writer of a key
//! waits until the first one commits or rolls back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::unique_rules::{KeyDefinition, UniqueKey, UniqueRule};
use super::{Cassie, CassieSession, TransactionRowChange, UniqueTransactionKey};
use crate::catalog::{Catalog, IndexKind, IndexMeta};
use cassie_runtime::CassieError;

/// What one DML statement changes about its tables' unique constraints.
#[derive(Debug, Default)]
pub(crate) struct StatementUniqueKeys {
    /// Every key that a changed row takes, or gives up.
    pub(crate) claims: BTreeSet<UniqueTransactionKey>,
    /// The table and id of every row that takes a key.
    pub(crate) rows: Vec<(String, String)>,
}

/// The keys an upsert's candidate rows have under its arbiter.
#[derive(Debug, Default)]
pub(crate) struct ArbiterKeys {
    claims: BTreeSet<UniqueTransactionKey>,
    candidates: Vec<(UniqueTransactionKey, Arc<KeyDefinition>, UniqueKey)>,
}

impl ArbiterKeys {
    pub(crate) fn claims(&self) -> &BTreeSet<UniqueTransactionKey> {
        &self.claims
    }

    /// The claims that no row staged in `collection` holds.
    pub(crate) fn unused_claims(
        &self,
        session: &CassieSession,
        collection: &str,
    ) -> Result<BTreeSet<UniqueTransactionKey>, CassieError> {
        let snapshot = session.staged_write_snapshot(collection);
        let mut unused = self.claims.clone();
        for (claim, definition, key) in &self.candidates {
            if unused.contains(claim)
                && snapshot
                    .ordered_changes()
                    .row_with_key(definition, key, None)?
                    .is_some()
            {
                unused.remove(claim);
            }
        }
        Ok(unused)
    }
}

impl Cassie {
    fn unique_transaction_key(
        &self,
        collection: &str,
        rule: &UniqueRule,
        key: &UniqueKey,
    ) -> Option<UniqueTransactionKey> {
        let constraint = rule.constraint()?;
        Some(UniqueTransactionKey {
            relation: self.midge.canonical_collection_name(collection),
            constraint: constraint.name.clone(),
            field: constraint.column.clone(),
            value: key.to_string(),
        })
    }

    /// Whether another open transaction has claimed `key`. The statement then
    /// waits for that transaction instead of failing.
    pub(super) fn is_unique_key_contended(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        rule: &UniqueRule,
        key: &UniqueKey,
    ) -> bool {
        let Some(session) = session.filter(|session| session.defers_unique_wait_duplicate()) else {
            return false;
        };
        session
            .transaction_unique_waits()
            .zip(self.unique_transaction_key(collection, rule, key))
            .is_some_and(|(waits, key)| {
                waits.has_other_owner(session.transaction_unique_owner_id(), &key)
            })
    }

    pub(crate) fn statement_unique_keys(
        &self,
        session: &CassieSession,
        changed_rows: &BTreeMap<String, BTreeSet<String>>,
        include_preimages: bool,
    ) -> Result<StatementUniqueKeys, CassieError> {
        let writes = session.transaction_write_snapshot();
        let mut keys = StatementUniqueKeys::default();
        for (collection, ids) in changed_rows {
            let rules = self.unique_rules(Some(session), collection)?;
            let claim = |payload: &serde_json::Value| -> Result<Vec<_>, CassieError> {
                let mut claims = Vec::new();
                for rule in rules.iter().filter(|rule| rule.constraint().is_some()) {
                    if let Some(key) = rule.key_of(&payload)? {
                        claims.extend(self.unique_transaction_key(collection, rule, &key));
                    }
                }
                Ok(claims)
            };
            if rules.iter().all(|rule| rule.constraint().is_none()) {
                continue;
            }
            let has_stored_rows = include_preimages
                && self
                    .midge
                    .current_row_schema_identity(collection)?
                    .is_some();
            let staged = writes.get(collection);
            for id in ids {
                if let Some(TransactionRowChange::Upsert(payload)) =
                    staged.and_then(|rows| rows.get(id))
                {
                    let claims = claim(&payload.unpack())?;
                    if !claims.is_empty() {
                        keys.rows.push((collection.clone(), id.clone()));
                        keys.claims.extend(claims);
                    }
                }
                if has_stored_rows {
                    if let Some(previous) = self.midge.get_document(collection, id)? {
                        keys.claims.extend(claim(&previous.payload)?);
                    }
                }
            }
        }
        Ok(keys)
    }

    /// Checks staged rows again, now that the statement owns their keys.
    pub(crate) fn recheck_unique_constraints(
        &self,
        session: &CassieSession,
        rows: &[(String, String)],
    ) -> Result<(), CassieError> {
        let writes = session.transaction_write_snapshot();
        for (collection, id) in rows {
            let Some(TransactionRowChange::Upsert(payload)) =
                writes.get(collection).and_then(|rows| rows.get(id))
            else {
                return Err(CassieError::Execution(
                    "unique-key wait lost its staged candidate".to_owned(),
                ));
            };
            let payload = payload.unpack();
            let rules = self.unique_rules(Some(session), collection)?;
            for rule in rules.iter() {
                let Some(constraint) = rule.constraint() else {
                    continue;
                };
                let Some(key) = rule.key_of(&payload)? else {
                    continue;
                };
                if self
                    .unique_key_owner(Some(session), collection, rule, &key, Some(id))?
                    .is_some()
                    && !self.is_unique_key_contended(Some(session), collection, rule, &key)
                {
                    let name = &constraint.name;
                    return Err(cassie_runtime::DiagnosticError::new(
                        "23505",
                        format!("duplicate key value violates unique constraint \"{name}\""),
                    )
                    .with_detail(duplicate_key_detail(&constraint.column, &payload))
                    .into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn upsert_arbiter_keys(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        columns: &[String],
        payloads: &[serde_json::Value],
    ) -> Result<ArbiterKeys, CassieError> {
        let rules = self.unique_rules(session, collection)?;
        let relation = self.midge.canonical_collection_name(collection);
        let mut keys = ArbiterKeys::default();
        for rule in rules.iter().filter(|rule| rule.compares_columns(columns)) {
            for payload in payloads {
                let Some(key) = rule.key_of(&payload)? else {
                    continue;
                };
                let claim = self
                    .unique_transaction_key(collection, rule, &key)
                    .unwrap_or_else(|| UniqueTransactionKey {
                        relation: relation.clone(),
                        constraint: rule.name().to_owned(),
                        field: columns.join(","),
                        value: key.to_string(),
                    });
                keys.claims.insert(claim.clone());
                keys.candidates
                    .push((claim, Arc::clone(rule.definition()), key));
            }
        }
        Ok(keys)
    }
}

fn duplicate_key_detail(column: &str, payload: &serde_json::Value) -> String {
    let value = payload.get(column).unwrap_or(&serde_json::Value::Null);
    let value = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned);
    format!("Key ({column})=({value}) already exists.")
}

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
