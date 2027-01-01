//! When the foreign keys of a transaction are checked, and `SET CONSTRAINTS`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::{CassieSession, SessionTransactionStatus};
use crate::app::foreign_key_checks::row_key;
use crate::app::Cassie;
use crate::catalog::{relation_belongs_to_database, relation_schema_name, FieldConstraint};
use crate::sql::ast::{IdentifierPath, SetConstraintsStatement};
use cassie_core::catalog::foreign_key::ForeignKeyTiming;
use cassie_runtime::{CassieError, DiagnosticError};

/// A foreign key: its table and its name.
pub(in crate::app) type KeyId = (String, String);

/// What `SET CONSTRAINTS` changed in one transaction. It lapses with that
/// transaction, which its generation identifies.
#[derive(Debug, Clone, Default)]
pub(super) struct ConstraintTiming {
    generation: u64,
    all: Option<bool>,
    named: BTreeMap<KeyId, bool>,
}

impl ConstraintTiming {
    /// For a statement that is a transaction of its own: nothing can follow it,
    /// so every key is checked with it.
    pub(super) fn immediate(generation: u64) -> Self {
        Self {
            generation,
            all: Some(false),
            named: BTreeMap::new(),
        }
    }

    fn defers(&self, generation: u64, table: &str, constraint: &FieldConstraint) -> bool {
        let initially = match constraint.foreign_key_timing() {
            ForeignKeyTiming::NotDeferrable => return false,
            ForeignKeyTiming::Deferrable => false,
            ForeignKeyTiming::InitiallyDeferred => true,
        };
        if self.generation != generation {
            return initially;
        }
        self.named
            .get(&key_id(table, constraint))
            .copied()
            .or(self.all)
            .unwrap_or(initially)
    }

    fn set(&mut self, generation: u64, keys: Option<BTreeSet<KeyId>>, deferred: bool) {
        if self.generation != generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
        if let Some(keys) = keys {
            self.named
                .extend(keys.into_iter().map(|key| (key, deferred)));
        } else {
            self.named.clear();
            self.all = Some(deferred);
        }
    }
}

fn key_id(table: &str, constraint: &FieldConstraint) -> KeyId {
    (
        table.to_owned(),
        constraint.foreign_key_constraint_name(table),
    )
}

/// The foreign keys that a check covers.
#[derive(Clone, Copy)]
pub(in crate::app) enum KeyChecks<'a> {
    /// At COMMIT, or for rows that belong to no transaction.
    All,
    /// Those that the transaction does not defer.
    Immediate,
    Named(&'a BTreeSet<KeyId>),
}

impl KeyChecks<'_> {
    pub(in crate::app) fn cover(
        self,
        session: Option<&CassieSession>,
        table: &str,
        constraint: &FieldConstraint,
    ) -> bool {
        match self {
            Self::All => true,
            Self::Immediate => {
                !session.is_some_and(|session| session.defers_foreign_key(table, constraint))
            }
            Self::Named(keys) => keys.contains(&key_id(table, constraint)),
        }
    }
}

impl CassieSession {
    /// Whether the open transaction checks this key of `table` at COMMIT.
    pub(crate) fn defers_foreign_key(&self, table: &str, constraint: &FieldConstraint) -> bool {
        if constraint.foreign_key_timing() == ForeignKeyTiming::NotDeferrable {
            return false;
        }
        let transaction = self.transaction.lock();
        transaction.status == SessionTransactionStatus::InTransaction
            && transaction
                .constraint_timing
                .defers(transaction.generation, table, constraint)
    }

    fn set_constraint_timing(&self, keys: Option<BTreeSet<KeyId>>, deferred: bool) {
        let mut transaction = self.transaction.lock();
        let generation = transaction.generation;
        transaction
            .constraint_timing
            .set(generation, keys, deferred);
    }
}

impl Cassie {
    /// The keys among `constraints` that a check has to look up for the row `id`
    /// of `collection` that becomes `payload`. A row that keeps the value it had
    /// before a `NOT VALID` key was added stays unchecked, as in `PostgreSQL`.
    pub(in crate::app) fn keys_to_check<'a>(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        constraints: &'a [FieldConstraint],
        (id, payload): (Option<&str>, &serde_json::Value),
        checks: KeyChecks<'_>,
    ) -> Result<Cow<'a, [FieldConstraint]>, CassieError> {
        if constraints
            .iter()
            .all(|constraint| constraint.foreign_key_terms.is_none())
        {
            return Ok(match checks {
                KeyChecks::Named(_) => Cow::Owned(
                    constraints
                        .iter()
                        .filter(|constraint| checks.cover(session, collection, constraint))
                        .cloned()
                        .collect(),
                ),
                _ => Cow::Borrowed(constraints),
            });
        }
        let mut kept = Vec::new();
        for constraint in constraints {
            if constraint.references_table.is_some()
                && (!checks.cover(session, collection, constraint)
                    || (constraint.foreign_key_not_valid()
                        && self.keeps_stored_key(collection, constraint, id, payload)?))
            {
                continue;
            }
            kept.push(constraint.clone());
        }
        Ok(Cow::Owned(kept))
    }

    /// The keys that a statement has to look up for a row that it adds.
    pub(in crate::app) fn new_row_keys<'a>(
        &self,
        session: &CassieSession,
        collection: &str,
        constraints: &'a [FieldConstraint],
        payload: &serde_json::Value,
    ) -> Result<Cow<'a, [FieldConstraint]>, CassieError> {
        let row = (None, payload);
        self.keys_to_check(
            Some(session),
            collection,
            constraints,
            row,
            KeyChecks::Immediate,
        )
    }

    fn keeps_stored_key(
        &self,
        collection: &str,
        constraint: &FieldConstraint,
        id: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<bool, CassieError> {
        let Some(id) = id else {
            return Ok(false);
        };
        let Some(stored) = self.midge.get_document(collection, id)? else {
            return Ok(false);
        };
        let schema = self.catalog.get_schema(collection);
        let fields = constraint
            .foreign_key_columns()
            .into_iter()
            .map(|(field, _)| field)
            .collect::<Vec<_>>();
        let key = |row: &serde_json::Value| row_key(schema.as_ref(), &fields, row);
        Ok(key(&stored.payload)? == key(payload)?)
    }

    /// Runs `SET CONSTRAINTS`. A key that becomes immediate is checked for the
    /// rows that the transaction has written so far.
    pub(in crate::app) fn execute_set_constraints(
        &self,
        session: &CassieSession,
        statement: &SetConstraintsStatement,
    ) -> Result<(), CassieError> {
        if !session.is_transaction_active() {
            return Ok(());
        }
        let keys = match &statement.names {
            Some(names) => Some(self.named_deferrable_keys(session, names, statement.deferred)?),
            None => None,
        };
        if !statement.deferred {
            self.validate_deferred_keys(session, keys.as_ref())?;
        }
        session.set_constraint_timing(keys, statement.deferred);
        Ok(())
    }

    /// Checks the deferred keys among `keys`, or all of them.
    fn validate_deferred_keys(
        &self,
        session: &CassieSession,
        keys: Option<&BTreeSet<KeyId>>,
    ) -> Result<(), CassieError> {
        let mut deferred = BTreeSet::new();
        for table in self.catalog.list_collections_canonical() {
            for constraint in self.catalog.get_constraints(&table.name) {
                let id = key_id(&table.name, &constraint);
                if session.defers_foreign_key(&table.name, &constraint)
                    && keys.is_none_or(|keys| keys.contains(&id))
                {
                    deferred.insert(id);
                }
            }
        }
        if deferred.is_empty() {
            return Ok(());
        }
        self.validate_staged_keys(session, KeyChecks::Named(&deferred))
    }

    /// COMMIT checks the keys that the published catalog holds. A key that this
    /// transaction created is only in its own catalog, so it is checked here.
    pub(in crate::app) fn validate_deferred_keys_of_staged_catalog(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        let Some(catalog) = session.transaction_catalog_overlay() else {
            return Ok(());
        };
        let mut staged = self.clone();
        staged.catalog = catalog;
        let database = session.current_database().unwrap_or(&self.default_database);
        let _storage = self.midge.enter_transactional_ddl_scope(
            database,
            session.transaction_storage_overlay()?,
            false,
        )?;
        staged.validate_deferred_keys(session, None)
    }

    /// The keys that `names` name. A name without a schema stands for the keys
    /// of the first schema of the search path that has one of that name.
    fn named_deferrable_keys(
        &self,
        session: &CassieSession,
        names: &[IdentifierPath],
        deferred: bool,
    ) -> Result<BTreeSet<KeyId>, CassieError> {
        let database = session
            .current_database()
            .unwrap_or(&self.default_database)
            .to_owned();
        let mut keys = BTreeSet::new();
        for path in names {
            let components = path.components();
            let Some((last, qualifiers)) = components.split_last() else {
                continue;
            };
            let name = last.value();
            let schemas = qualifiers.last().map_or_else(
                || session.cached_search_path(),
                |schema| vec![schema.value().to_owned()],
            );
            let mut found = Vec::new();
            for schema in schemas {
                found = self.constraints_named(&database, &schema, name);
                if !found.is_empty() {
                    break;
                }
            }
            if found.is_empty() {
                return Err(DiagnosticError::new(
                    "42704",
                    format!("constraint \"{name}\" does not exist"),
                )
                .into());
            }
            for (table, constraint) in found {
                if constraint.foreign_key_timing() == ForeignKeyTiming::NotDeferrable
                    || constraint.foreign_key_constraint_name(&table) != name
                {
                    // It is immediate already.
                    if !deferred {
                        continue;
                    }
                    return Err(DiagnosticError::new(
                        "42809",
                        format!("constraint \"{name}\" is not deferrable"),
                    )
                    .into());
                }
                keys.insert(key_id(&table, &constraint));
            }
        }
        Ok(keys)
    }

    fn constraints_named(
        &self,
        database: &str,
        schema: &str,
        name: &str,
    ) -> Vec<(String, FieldConstraint)> {
        let mut found = Vec::new();
        for table in self.catalog.list_collections_canonical() {
            if !relation_belongs_to_database(&table.name, database)
                || !relation_schema_name(&table.name).eq_ignore_ascii_case(schema)
            {
                continue;
            }
            for constraint in self.catalog.get_constraints(&table.name) {
                if constraint.holds_name(&table.name, name) {
                    found.push((table.name.clone(), constraint));
                }
            }
        }
        found
    }
}
