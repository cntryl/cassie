//! The one number of each column that the catalog views refer to.

use std::collections::HashMap;

use cassie_storage::adapter::Midge;
use cassie_storage::row_blob::RowSchema;

use crate::catalog::{relation_belongs_to_database, Catalog};
use crate::types::DataType;

/// A column of a table as the catalog views list it.
pub(crate) struct ListedColumn {
    pub(crate) name: String,
    pub(crate) data_type: DataType,
    pub(crate) number: u32,
    pub(crate) retired: bool,
}

/// The columns of `table` with their numbers. Midge allocates field IDs in
/// ascending order and keeps them when a column is dropped, so they serve as
/// the stable attribute numbers. A table that another session dropped or
/// renamed, but that the statement's catalog still lists, has no stored row
/// schema left: its columns are numbered by their position in that catalog.
///
/// # Errors
/// Fails when the table's row schema cannot be read.
pub(crate) fn listed_columns(
    catalog: &Catalog,
    midge: &Midge,
    table: &str,
) -> Result<Vec<ListedColumn>, cassie_runtime::CassieError> {
    match midge
        .row_schema(table)
        .map_err(cassie_runtime::CassieError::from)
    {
        Ok(row_schema) => Ok(row_schema
            .fields
            .into_iter()
            .map(|field| ListedColumn {
                name: field.name,
                data_type: field.data_type,
                number: field.field_id,
                retired: field.retired,
            })
            .collect()),
        Err(cassie_runtime::CassieError::CollectionNotFound(_)) => {
            Ok(catalog.get_schema(table).map_or_else(Vec::new, |schema| {
                schema
                    .fields
                    .into_iter()
                    .zip(1..)
                    .map(|(field, number)| ListedColumn {
                        name: field.name,
                        data_type: field.data_type,
                        number,
                        retired: false,
                    })
                    .collect()
            }))
        }
        Err(error) => Err(error),
    }
}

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
            let current = listed_columns(catalog, midge, &collection.name)?
                .into_iter()
                .filter(|column| !column.retired)
                .map(|column| (column.name, i64::from(column.number)))
                .collect::<Vec<_>>();
            // A REPEATABLE READ view lists the columns from before a change
            // that another session has made since.
            let columns = match midge.retained_row_schema(&collection.name)? {
                Some(retained) if !lists(catalog, &collection.name, &current) => numbered(retained),
                _ => current,
            };
            tables.insert(collection.name, columns);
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

/// The columns of one table with their numbers.
pub(crate) fn table_columns(
    catalog: &Catalog,
    midge: &Midge,
    table: &str,
) -> Result<Vec<(String, i16)>, cassie_runtime::CassieError> {
    let columns = listed_columns(catalog, midge, table)?;
    Ok(columns
        .into_iter()
        .filter(|column| !column.retired)
        .filter_map(|column| Some((column.name, i16::try_from(column.number).ok()?)))
        .collect())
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
