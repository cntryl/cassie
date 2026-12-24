//! The one number of each column that the catalog views refer to.

use std::collections::HashMap;

use cassie_storage::adapter::Midge;
use cassie_storage::row_blob::RowSchema;

use crate::catalog::{relation_belongs_to_database, Catalog};

/// The numbers `pg_attribute.attnum` gives the columns of relations.
///
/// A table keeps the number of a column when an earlier one is dropped; every
/// other relation numbers its columns by position.
pub(crate) struct ColumnNumbers<'a> {
    catalog: &'a Catalog,
    tables: HashMap<String, Vec<(String, i64)>>,
}

impl<'a> ColumnNumbers<'a> {
    /// Reads the column numbers of the tables of `current_database`.
    ///
    /// # Errors
    /// Fails when a table's row schema cannot be read.
    pub(crate) fn load(
        catalog: &'a Catalog,
        midge: &Midge,
        current_database: Option<&str>,
    ) -> Result<Self, cassie_runtime::CassieError> {
        let mut tables = HashMap::new();
        for collection in catalog.list_collections_canonical() {
            if current_database
                .is_some_and(|database| !relation_belongs_to_database(&collection.name, database))
            {
                continue;
            }
            let current = match midge
                .row_schema(&collection.name)
                .map_err(cassie_runtime::CassieError::from)
            {
                Ok(row_schema) => Some(numbered(row_schema)),
                // The statement's catalog still lists a table that another
                // session dropped.
                Err(cassie_runtime::CassieError::CollectionNotFound(_)) => None,
                Err(error) => return Err(error),
            };
            // A REPEATABLE READ view lists the columns from before a change
            // that another session has made since.
            let columns = match midge.retained_row_schema(&collection.name)? {
                Some(retained)
                    if !current
                        .as_ref()
                        .is_some_and(|columns| lists(catalog, &collection.name, columns)) =>
                {
                    Some(numbered(retained))
                }
                _ => current,
            };
            if let Some(columns) = columns {
                tables.insert(collection.name, columns);
            }
        }
        Ok(Self { catalog, tables })
    }

    pub(crate) fn catalog(&self) -> &'a Catalog {
        self.catalog
    }

    /// The number of the column of `relation` whose stored name `matches`.
    pub(crate) fn find(&self, relation: &str, matches: impl Fn(&str) -> bool) -> Option<i64> {
        let table = self
            .catalog
            .get_collection(relation)
            .and_then(|collection| self.tables.get(&collection.name));
        if let Some((_, number)) =
            table.and_then(|columns| columns.iter().find(|(name, _)| matches(name)))
        {
            return Some(*number);
        }
        let schema = self.catalog.get_schema(relation)?;
        let position = schema
            .fields
            .iter()
            .position(|field| matches(&field.name))?;
        i64::try_from(position + 1).ok()
    }
}

/// The columns of a table with their numbers.
fn numbered(row_schema: RowSchema) -> Vec<(String, i64)> {
    row_schema
        .fields
        .into_iter()
        .filter(|field| !field.retired)
        .map(|field| (field.name, i64::from(field.field_id)))
        .collect()
}

/// Whether the catalog lists exactly `columns` for `relation`.
fn lists(catalog: &Catalog, relation: &str, columns: &[(String, i64)]) -> bool {
    catalog.get_schema(relation).is_some_and(|schema| {
        schema
            .fields
            .iter()
            .map(|field| &field.name)
            .eq(columns.iter().map(|(name, _)| name))
    })
}
