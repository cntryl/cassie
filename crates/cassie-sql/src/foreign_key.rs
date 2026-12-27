//! The foreign key that a constraint record holds. The record belongs to the
//! first column of the key and lists the others in its terms.

use cassie_core::catalog::foreign_key::{ForeignKeyTerms, ForeignKeyTiming};

use crate::column_identifier::ColumnIdentifierPath;
use crate::declarations::FieldConstraint;

impl<A> FieldConstraint<A> {
    /// The columns of the key, each with the column it refers to. Empty when the
    /// record holds no bound key.
    #[must_use]
    pub fn foreign_key_columns(&self) -> Vec<(&str, &str)> {
        let Some(first) = self
            .references_table
            .as_ref()
            .and(self.references_field.as_deref())
        else {
            return Vec::new();
        };
        std::iter::once((self.field.as_str(), first))
            .chain(self.further_key_columns())
            .collect()
    }

    fn further_key_columns(&self) -> impl Iterator<Item = (&str, &str)> {
        self.foreign_key_terms
            .iter()
            .flat_map(|terms| &terms.further_columns)
            .filter_map(|column| Some((column.field.as_str(), column.references_field.as_deref()?)))
    }

    /// Whether the key joins more than one column.
    #[must_use]
    pub fn is_composite_foreign_key(&self) -> bool {
        self.foreign_key_terms
            .as_ref()
            .is_some_and(|terms| !terms.further_columns.is_empty())
    }

    /// Whether the column `field` of the record's own table is part of the key.
    #[must_use]
    pub fn foreign_key_uses(&self, field: &str) -> bool {
        self.references_table.is_some()
            && (ColumnIdentifierPath::same_stored_field(&self.field, field)
                || self
                    .foreign_key_terms
                    .iter()
                    .flat_map(|terms| &terms.further_columns)
                    .any(|column| ColumnIdentifierPath::same_stored_field(&column.field, field)))
    }

    /// Whether the key refers to the column `field`.
    #[must_use]
    pub fn foreign_key_refers_to(&self, field: &str) -> bool {
        self.foreign_key_columns()
            .iter()
            .any(|(_, target)| ColumnIdentifierPath::same_stored_field(target, field))
    }

    /// Points the key at `next` where it refers to `current`.
    pub fn rename_foreign_key_target(&mut self, current: &str, next: &str) -> bool {
        let mut changed = false;
        let further = self
            .foreign_key_terms
            .iter_mut()
            .flat_map(|terms| &mut terms.further_columns)
            .filter_map(|column| column.references_field.as_mut());
        for target in self.references_field.iter_mut().chain(further) {
            if ColumnIdentifierPath::same_stored_field(target, current) {
                next.clone_into(target);
                changed = true;
            }
        }
        changed
    }

    /// Follows a rename of a further column of the key.
    pub(crate) fn rename_further_key_column(&mut self, current: &str, next: &str) -> bool {
        let mut changed = false;
        for column in self
            .foreign_key_terms
            .iter_mut()
            .flat_map(|terms| &mut terms.further_columns)
            .filter(|column| column.field == current)
        {
            next.clone_into(&mut column.field);
            changed = true;
        }
        changed
    }

    #[must_use]
    pub fn foreign_key_timing(&self) -> ForeignKeyTiming {
        self.foreign_key_terms
            .as_ref()
            .map_or_else(ForeignKeyTiming::default, |terms| terms.timing)
    }

    /// Whether rows from before the key may lack their parent.
    #[must_use]
    pub fn foreign_key_not_valid(&self) -> bool {
        self.foreign_key_terms
            .as_ref()
            .is_some_and(|terms| terms.not_valid)
    }

    /// Records that every row has its parent.
    pub fn mark_foreign_key_valid(&mut self) {
        if let Some(terms) = self.foreign_key_terms.take() {
            self.foreign_key_terms = ForeignKeyTerms {
                not_valid: false,
                ..terms
            }
            .declared();
        }
    }

    /// What a generated name lists: every column of the key.
    pub(crate) fn foreign_key_label(&self) -> String {
        std::iter::once(&self.field)
            .chain(
                self.foreign_key_terms
                    .iter()
                    .flat_map(|terms| &terms.further_columns)
                    .map(|column| &column.field),
            )
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("_")
    }
}
