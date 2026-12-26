//! Earlier versions could store a `CHECK` under a name that its column no longer
//! had, or in another spelling, so that no row was checked. Startup points such
//! a constraint at the column when only the case differs, and reports any other.

use super::Cassie;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

impl Cassie {
    /// Repairs, or reports, the stored CHECKs that name no column of their table.
    pub(super) fn repair_stale_checks(&self) -> Result<(), CassieError> {
        for collection in self.catalog.list_collections_canonical() {
            let Some(schema) = self.catalog.get_schema(&collection.name) else {
                continue;
            };
            let columns = schema
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>();
            let mut constraints = self.catalog.get_constraints(&collection.name);
            let mut changed = false;
            for constraint in &mut constraints {
                if constraint.check.is_none() || columns.contains(&constraint.field.as_str()) {
                    continue;
                }
                let name = constraint.check_constraint_name(&collection.name);
                let stale = constraint.field.clone();
                if let Some(column) = only_spelling_of(&stale, &columns) {
                    // The name stays, also when it is generated from the column.
                    constraint.check_name = Some(name);
                    constraint.rename_column(&stale, column);
                    changed = true;
                } else {
                    tracing::warn!(
                        table = %collection.name,
                        constraint = %name,
                        column = %stale,
                        "the CHECK names no column and protects nothing: drop and add it again"
                    );
                }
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
}

/// The one column of `columns` that `stale` spells in another way.
fn only_spelling_of<'a>(stale: &str, columns: &[&'a str]) -> Option<&'a str> {
    let mut spelled = columns.iter().copied().filter(|column| {
        column.eq_ignore_ascii_case(stale)
            || ColumnIdentifierPath::reference_matches_stored(stale, column)
    });
    spelled.next().filter(|_| spelled.next().is_none())
}
