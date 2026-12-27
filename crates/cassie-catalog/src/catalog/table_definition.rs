//! The parts of a table definition that rows staged for a later COMMIT rely on.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::hash::Hasher;

use super::{name_matches, Catalog, FieldConstraint};
use cassie_core::types::DataType;

/// Which table a statement staged rows for, their layout, and the rules it
/// checked them against.
///
/// COMMIT itself applies the current indexes, unique keys and foreign keys, so
/// they are not part of it. Neither are defaults, which staged rows carry.
#[derive(Debug, Clone, PartialEq)]
pub struct TableDefinition {
    storage_id: u64,
    row_type_revision: u64,
    /// Types of the composite columns: their attributes change without a new
    /// revision of the table's own row type.
    composites: Vec<DataType>,
    /// Fingerprints of the `NOT NULL` and `CHECK` rules.
    row_rules: Vec<u64>,
}

impl TableDefinition {
    /// The identity that a rename keeps and a re-created table does not share.
    #[must_use]
    pub const fn storage_id(&self) -> u64 {
        self.storage_id
    }

    /// Whether rows staged under `staged` are rows of this definition: the same
    /// table with the same layout and no rule that they were not checked for.
    #[must_use]
    pub fn accepts_rows_of(&self, staged: &Self) -> bool {
        self.storage_id == staged.storage_id
            && self.row_type_revision == staged.row_type_revision
            && self.composites == staged.composites
            && self
                .row_rules
                .iter()
                .all(|rule| staged.row_rules.contains(rule))
    }
}

impl Catalog {
    /// The stored name of `table` and the definition its staged rows rely on.
    #[must_use]
    pub fn table_definition(&self, table: &str) -> Option<(String, TableDefinition)> {
        let (name, storage_id, row_type_revision) = {
            let collections = self.state.collections().read();
            let metadata = stored(&collections, table)?;
            (
                metadata.name.clone(),
                metadata.storage_id,
                metadata.row_type_revision,
            )
        };
        super::metadata::record_constraint_list_read();
        let mut row_rules = stored(&self.state.objects().constraints.read(), &name)
            .map_or_else(Default::default, |constraints| row_rules(constraints));
        let mut composites = Vec::new();
        let mut domains = Vec::new();
        if let Some(schema) = stored(&self.state.schemas().read(), &name) {
            for field in &schema.fields {
                if holds_composite(&field.data_type) {
                    composites.push(field.data_type.clone());
                }
                if let Some(domain) = &field.domain {
                    domains.push((field.name.clone(), domain.oid));
                }
            }
        }
        // ALTER DOMAIN updates the catalog independently of the column's
        // descriptor. Compare only rules that apply to newly written values.
        for (field, oid) in domains {
            let domain = self.get_domain_type_by_oid(oid)?;
            if domain.not_null {
                row_rules.push(fingerprint(&("domain not null", &field, oid)));
            }
            for check in &domain.checks {
                row_rules.push(fingerprint(&("domain check", &field, oid, &check.sql)));
            }
        }
        Some((
            name,
            TableDefinition {
                storage_id,
                row_type_revision,
                composites,
                row_rules,
            },
        ))
    }
}

fn stored<'a, T>(records: &'a HashMap<String, T>, name: &str) -> Option<&'a T> {
    records.get(name).or_else(|| {
        records
            .iter()
            .find(|(stored, _)| name_matches(stored, name))
            .map(|(_, record)| record)
    })
}

fn holds_composite(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Composite(_) => true,
        DataType::Array(item) => holds_composite(item),
        _ => false,
    }
}

fn row_rules(constraints: &[FieldConstraint]) -> Vec<u64> {
    let mut rules = Vec::new();
    for constraint in constraints {
        if constraint.not_null || constraint.primary_key {
            rules.push(fingerprint(&("not null", &constraint.field)));
        }
        if let Some(check) = &constraint.check {
            rules.push(fingerprint(check));
        }
    }
    rules
}

/// Hashes the debug form, which spells out a rule with its bound expression.
fn fingerprint(rule: &impl fmt::Debug) -> u64 {
    struct Digest(DefaultHasher);

    impl fmt::Write for Digest {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0.write(text.as_bytes());
            Ok(())
        }
    }

    let mut digest = Digest(DefaultHasher::new());
    // Writing to a hasher cannot fail.
    let _ = write!(digest, "{rule:?}");
    digest.0.finish()
}

#[cfg(test)]
#[path = "table_definition_tests.rs"]
mod tests;
