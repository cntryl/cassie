//! Earlier versions restored a database with the sequences of its source: a
//! restored sequence still belonged to the table it was copied from, and the
//! `SERIAL` and identity columns of a copy of the default database still drew
//! from there. Startup gives the restored tables their own sequences.

use super::Cassie;
use crate::catalog::{
    canonical_nextval_expression, parse_nextval_default_expression, relation_database_name,
    FieldConstraint, SequenceMeta,
};
use cassie_core::catalog::scope::relation_name_in_database;
use cassie_runtime::CassieError;

impl Cassie {
    /// Gives `sequence` to the table of its own database that has the name of
    /// its owner, if it belongs to a table of another database.
    pub(super) fn repair_restored_sequence_owner(
        &self,
        mut sequence: SequenceMeta,
    ) -> Result<SequenceMeta, CassieError> {
        let Some(database) = self.restorable_database(&sequence.name) else {
            return Ok(sequence);
        };
        let Some(owner) = sequence.owned_by.as_mut() else {
            return Ok(sequence);
        };
        let Some(table) = name_to_move(&owner.table, &database) else {
            return Ok(sequence);
        };
        owner.table = table;
        self.midge.put_sequence(&sequence)?;
        Ok(sequence)
    }

    /// Points every column default and foreign key that names a relation of
    /// another database at the one of its own database. The sequence takes over
    /// the numbers first and the constraints are stored last, so a startup that
    /// stopped in between finishes the next time.
    pub(super) fn repair_restored_constraints(&self) -> Result<(), CassieError> {
        for collection in self.catalog.list_collections_canonical() {
            let Some(database) = self.restorable_database(&collection.name) else {
                continue;
            };
            if !self
                .catalog
                .get_constraints(&collection.name)
                .iter()
                .any(|constraint| names_another_database(constraint, &database))
            {
                continue;
            }
            let mut constraints = crate::catalog::constraints::attach_storage_constraints(
                self.midge.load_constraints(&collection.name)?,
            );
            let mut changed = false;
            for constraint in &mut constraints {
                changed |= self.repair_restored_default(constraint, &database)?;
                changed |= self.repair_restored_reference(constraint, &database);
            }
            if changed {
                self.midge
                    .save_constraints(&collection.name, &constraints)?;
                self.catalog
                    .register_constraints(&collection.name, constraints);
            }
        }
        Ok(())
    }

    fn repair_restored_default(
        &self,
        constraint: &mut FieldConstraint,
        database: &str,
    ) -> Result<bool, CassieError> {
        let Some(stored) = constraint.default_sequence.as_deref() else {
            return Ok(false);
        };
        let moved = name_to_move(stored, database);
        if moved.is_none() && !expression_names_another_database(constraint, database) {
            return Ok(false);
        }
        let own = moved.clone().unwrap_or_else(|| stored.to_owned());
        let Some(sequence) = self.midge.get_sequence(&own)? else {
            return Ok(false);
        };
        if moved.is_some() {
            self.take_over_numbers(stored, sequence)?;
        }
        if constraint
            .default_expression
            .as_deref()
            .and_then(parse_nextval_default_expression)
            .is_some()
        {
            constraint.default_expression = Some(canonical_nextval_expression(&own));
        }
        constraint.default_sequence = Some(own);
        Ok(true)
    }

    /// Moves `own` past the numbers that rows of its table already took from
    /// the sequence `drawn_from`.
    fn take_over_numbers(
        &self,
        drawn_from: &str,
        mut own: SequenceMeta,
    ) -> Result<(), CassieError> {
        let Some(source) = self.midge.get_sequence(drawn_from)? else {
            return Ok(());
        };
        if !is_ahead(&source, &own) {
            return Ok(());
        }
        own.set_cursor(source.cursor());
        self.midge.put_sequence(&own)?;
        self.catalog.register_sequence(own);
        Ok(())
    }

    fn repair_restored_reference(&self, constraint: &mut FieldConstraint, database: &str) -> bool {
        let moved = constraint
            .references_table
            .as_deref()
            .and_then(|table| name_to_move(table, database))
            .filter(|table| self.catalog.get_collection(table).is_some());
        let changed = moved.is_some();
        if changed {
            constraint.references_table = moved;
        }
        changed
    }

    /// The database of the relation `name`, unless it is the default one, which
    /// is never restored into and whose own names may leave the database out.
    fn restorable_database(&self, name: &str) -> Option<String> {
        relation_database_name(name)
            .filter(|database| !database.eq_ignore_ascii_case(&self.default_database))
    }
}

/// `name` as a relation of `database`, if it names one of another database. A
/// name without a database means the default one.
fn name_to_move(name: &str, database: &str) -> Option<String> {
    let elsewhere = relation_database_name(name)
        .is_none_or(|named_database| !named_database.eq_ignore_ascii_case(database));
    elsewhere
        .then(|| relation_name_in_database(name, database))
        .flatten()
}

fn names_another_database(constraint: &FieldConstraint, database: &str) -> bool {
    [&constraint.default_sequence, &constraint.references_table]
        .into_iter()
        .flatten()
        .any(|name| name_to_move(name, database).is_some())
        || expression_names_another_database(constraint, database)
}

fn expression_names_another_database(constraint: &FieldConstraint, database: &str) -> bool {
    constraint.default_sequence.is_some()
        && constraint
            .default_expression
            .as_deref()
            .and_then(parse_nextval_default_expression)
            .is_some_and(|sequence| name_to_move(&sequence, database).is_some())
}

/// Whether `source` gave numbers that `own` has yet to give.
fn is_ahead(source: &SequenceMeta, own: &SequenceMeta) -> bool {
    let (given, next) = (source.current_value, own.current_value);
    let further = if own.increment_by > 0 {
        given > next
    } else {
        given < next
    };
    source.is_called
        && (own.min_value..=own.max_value).contains(&given)
        && (source.increment_by > 0) == (own.increment_by > 0)
        && (further || (given == next && !own.is_called))
}
