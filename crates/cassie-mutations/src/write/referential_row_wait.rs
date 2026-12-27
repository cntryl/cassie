//! Retain the reverse foreign-key dependencies a waiting mutation can invoke.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;

use super::referential_action::ForeignKeyAction;

use cassie_catalog::catalog::collections::CollectionStorageMode;
use cassie_catalog::catalog::constraints::FieldConstraint;
use cassie_catalog::catalog::Catalog;
use cassie_catalog::subquery_outcome::SubqueryOutcome;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_runtime::CassieError;
use cassie_sql::ast::Expr;
use cassie_sql::column_identifier::ColumnIdentifierPath;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Delete,
    Update(String),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Probe {
    table: String,
    action: Action,
}

impl Probe {
    fn references(&self, field: &str) -> bool {
        match &self.action {
            Action::Delete => true,
            Action::Update(changed) => ColumnIdentifierPath::matches_stored_field(changed, field),
        }
    }

    fn retained_name_bytes(&self) -> Result<usize, CassieError> {
        let field_bytes = match &self.action {
            Action::Delete => 0,
            Action::Update(field) => field.capacity(),
        };
        add(self.table.capacity(), field_bytes)
    }

    /// What a change of the parent does to the rows that refer to it. An action
    /// writes every column of the key.
    fn child_actions(&self, constraint: &FieldConstraint) -> Vec<Action> {
        let foreign_action = match self.action {
            Action::Delete => ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref()),
            Action::Update(_) => {
                ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref())
            }
        };
        match (&self.action, foreign_action) {
            (Action::Delete, ForeignKeyAction::Cascade) => vec![Action::Delete],
            (
                _,
                ForeignKeyAction::Cascade
                | ForeignKeyAction::SetNull
                | ForeignKeyAction::SetDefault,
            ) => constraint
                .foreign_key_columns()
                .into_iter()
                .map(|(field, _)| Action::Update(field.to_owned()))
                .collect(),
            (_, ForeignKeyAction::NoAction | ForeignKeyAction::Restrict) => Vec::new(),
        }
    }
}

#[derive(PartialEq)]
struct Incoming {
    table: String,
    storage_id: u64,
    row_type_revision: u64,
    storage_mode: CollectionStorageMode,
    storage_version: u16,
    constraint: FieldConstraint,
}

impl Incoming {
    fn key(&self) -> (&str, &str, Option<&str>, Option<u32>, Option<&str>) {
        (
            &self.table,
            &self.constraint.field,
            self.constraint.foreign_key_name.as_deref(),
            self.constraint.foreign_key_ordinal,
            self.constraint.references_field.as_deref(),
        )
    }
}

#[derive(PartialEq)]
struct Witness {
    incoming: Vec<Incoming>,
    child_write_constraints: Vec<FieldConstraint>,
}

pub struct ReferenceProof {
    witnesses: BTreeMap<Probe, Witness>,
    unverified_child_check: bool,
    memory: QueryMemoryReservation,
}

impl ReferenceProof {
    /// Capture the reverse foreign-key witnesses for a mutation of `target`.
    ///
    /// `uses_live_catalog` reports whether a bound CHECK expression depends on
    /// live catalog state; the engine supplies the expression-owned predicate.
    ///
    /// # Errors
    /// Returns memory-budget, cancellation, or catalog snapshot errors.
    pub fn capture<'a>(
        catalog: &Catalog,
        target: &str,
        deletes: bool,
        updates: impl Iterator<Item = &'a str>,
        uses_live_catalog: impl Fn(&Expr<SubqueryOutcome>) -> bool,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let mut proof = Self {
            witnesses: BTreeMap::new(),
            unverified_child_check: false,
            memory: controls.reserve_query_memory(0)?,
        };
        let mut scheduled = BTreeSet::new();
        let mut pending = Vec::new();
        let actions = deletes
            .then_some(Action::Delete)
            .into_iter()
            .chain(updates.map(|field| Action::Update(field.to_owned())));
        for action in actions {
            schedule(
                &mut scheduled,
                &mut pending,
                Probe {
                    table: target.to_owned(),
                    action,
                },
                &mut proof.memory,
            )?;
        }
        while let Some(probe) = pending.pop() {
            controls.check_interruption()?;
            let mut incoming = AccountedVec::try_new(controls)?;
            catalog.visit_referencing_constraints(
                &probe.table,
                controls,
                |child, constraint| {
                    if constraint
                        .foreign_key_columns()
                        .iter()
                        .any(|(_, field)| probe.references(field))
                    {
                        let bytes = add(
                            child.name.capacity(),
                            Catalog::row_constraint_retained_bytes(constraint, controls)?,
                        )?;
                        incoming.try_push_with(bytes, || Incoming {
                            table: child.name.clone(),
                            storage_id: child.storage_id,
                            row_type_revision: child.row_type_revision,
                            storage_mode: child.storage_mode,
                            storage_version: child.storage_version,
                            constraint: constraint.clone(),
                        })?;
                    }
                    Ok(())
                },
            )?;
            let child_write_constraints = if matches!(probe.action, Action::Update(_))
                && probe.table != target
            {
                let (constraints, retained) =
                    catalog.retain_row_constraints(&probe.table, controls)?;
                proof.memory.absorb(retained);
                proof.unverified_child_check |= constraints.iter().any(|constraint| {
                    constraint
                        .check
                        .as_ref()
                        .and_then(|check| check.bound_expression.as_deref())
                        .is_some_and(&uses_live_catalog)
                }) || catalog
                    .get_schema(&probe.table)
                    .is_some_and(|schema| schema.fields.iter().any(|field| field.domain.is_some()));
                constraints
            } else {
                Vec::new()
            };
            let (mut incoming, retained) = incoming.into_parts();
            proof.memory.absorb(retained);
            // Exact spelling breaks the catalog visitor's case-folded ties.
            incoming.sort_unstable_by(|left, right| left.key().cmp(&right.key()));
            // Child UPDATE enters update_existing_row again for the changed
            // fields. Child DELETE only walks further for a delete cascade.
            for edge in &incoming {
                for action in probe.child_actions(&edge.constraint) {
                    schedule(
                        &mut scheduled,
                        &mut pending,
                        Probe {
                            table: edge.table.clone(),
                            action,
                        },
                        &mut proof.memory,
                    )?;
                }
            }
            proof.witnesses.insert(
                probe,
                Witness {
                    incoming,
                    child_write_constraints,
                },
            );
        }
        Ok(proof)
    }

    /// Whether this captured proof still matches the `current` proof.
    #[must_use]
    pub fn still_valid(&self, current: &Self, binding_changed: bool) -> bool {
        (!binding_changed || (!self.unverified_child_check && !current.unverified_child_check))
            && self.witnesses == current.witnesses
    }
}

fn schedule(
    scheduled: &mut BTreeSet<Probe>,
    pending: &mut Vec<Probe>,
    probe: Probe,
    memory: &mut QueryMemoryReservation,
) -> Result<(), CassieError> {
    if scheduled.contains(&probe) {
        return Ok(());
    }
    // The set and the pending/proof directory own separate keys until capture
    // finishes. Keep the reservation with the completed proof.
    let named_bytes = probe.retained_name_bytes()?;
    let bytes = add(
        3 * size_of::<Probe>() + size_of::<Witness>() + 4 * size_of::<usize>(),
        add(named_bytes, named_bytes)?,
    )?;
    memory.try_grow(bytes)?;
    scheduled.insert(probe.clone());
    pending.push(probe);
    Ok(())
}
