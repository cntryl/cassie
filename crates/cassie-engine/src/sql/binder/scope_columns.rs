//! The columns of a scope, and the lookup keys of the qualified ones.

use crate::sql::ColumnIdentifierPath;
use crate::types::{FieldSchema, Schema};
use std::collections::HashSet;
use std::sync::OnceLock;

/// The validation of a statement asks for the same columns for every node of an
/// expression, so their keys are made once.
pub(super) struct ScopeColumns {
    schema: Schema,
    qualified: OnceLock<HashSet<String>>,
}

impl ScopeColumns {
    /// Whether a qualified column of the scope has the lookup key of `column`.
    pub(super) fn has_qualified(&self, column: &ColumnIdentifierPath) -> bool {
        self.qualified
            .get_or_init(|| {
                let paths = self.schema.fields.iter();
                paths
                    .filter_map(|field| ColumnIdentifierPath::parse(&field.name).ok())
                    .filter(ColumnIdentifierPath::is_qualified)
                    .map(|path| path.lookup_key())
                    .collect()
            })
            .contains(&column.lookup_key())
    }

    /// The fields to change. Their keys are made again after that.
    pub(super) fn fields_mut(&mut self) -> &mut Vec<FieldSchema> {
        self.qualified.take();
        &mut self.schema.fields
    }
}

impl From<Schema> for ScopeColumns {
    fn from(schema: Schema) -> Self {
        Self {
            schema,
            qualified: OnceLock::new(),
        }
    }
}

impl std::ops::Deref for ScopeColumns {
    type Target = Schema;

    fn deref(&self) -> &Schema {
        &self.schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DataType;

    fn has(columns: &ScopeColumns, name: &str) -> bool {
        columns.has_qualified(&ColumnIdentifierPath::parse(name).expect("a column name"))
    }

    /// Refs #2986.
    #[test]
    fn should_know_a_qualified_column_that_was_added_after_a_lookup() {
        // Arrange
        let mut columns = ScopeColumns::from(Schema::from_iter([
            ("p.id".to_owned(), DataType::Text),
            ("v".to_owned(), DataType::Text),
        ]));
        let before = ["P.ID", "v", "excluded.id"].map(|name| has(&columns, name));

        // Act
        columns.fields_mut().push(FieldSchema {
            name: "excluded.id".to_owned(),
            data_type: DataType::Text,
            nullable: true,
        });
        let after = ["P.ID", "v", "excluded.id"].map(|name| has(&columns, name));

        // Assert
        assert_eq!(before, [true, false, false]);
        assert_eq!(after, [true, false, true]);
    }
}
