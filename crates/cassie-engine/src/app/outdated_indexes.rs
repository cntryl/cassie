//! Indexes with an expression or a condition that an earlier version built, or
//! whose values this version computes otherwise.
//!
//! Their keys can differ from the values that a query computes, so nothing
//! reads or writes them. Startup rebuilds each one before a client connects.
//! An index that cannot be rebuilt stays out of use, and a unique one refuses
//! new rows until it is dropped or rebuilt.

use cassie_runtime::CassieError;
use cassie_storage::row_blob::RowSchema;

use super::Cassie;
use crate::catalog::{local_name, IndexMeta, RelationId};
use crate::sql::ast::Expr;
use crate::sql::binder::IndexDefinition;

impl Cassie {
    /// Rebuilds the outdated indexes of every table. The server starts with
    /// those that fail as well, and the log names them each time.
    pub(super) fn rebuild_outdated_indexes(&self) {
        for index in self.catalog.all_indexes_snapshot() {
            if !index.is_outdated() {
                continue;
            }
            match self.rebuild_outdated_index(&index) {
                Ok(()) => {
                    tracing::info!(index = %index.name, "rebuilt an index of an earlier version");
                }
                Err(error) => report(&index, &error.to_string()),
            }
        }
    }

    /// Names the outdated indexes of `database`, which the next start rebuilds.
    pub(super) fn report_outdated_indexes(&self, database: &str) {
        for index in self.publication_catalog.all_indexes_snapshot() {
            if index.is_outdated() && self.database_of(&index.collection) == database {
                report(&index, "the next start of the server rebuilds it");
            }
        }
    }

    /// Rebuilds `index`, as the catalog holds it, from the rows of its table.
    ///
    /// # Errors
    ///
    /// Returns `23505` for duplicate rows, `42P17` for an expression that
    /// depends on the session, and the error of a key that has no value. The
    /// index then stays as it was.
    pub(crate) fn rebuild_outdated_index(&self, index: &IndexMeta) -> Result<(), CassieError> {
        let definition = self.current_index_definition(index)?;
        let mut rebuilt = self.midge.replace_outdated_scalar_index(&definition)?;
        rebuilt.collection.clone_from(&index.collection);
        self.catalog.register_index(rebuilt);
        Ok(())
    }

    /// `index` as this version would create it for the same table.
    ///
    /// # Errors
    ///
    /// Returns the error that `CREATE INDEX` gives for the definition.
    pub(crate) fn current_index_definition(
        &self,
        index: &IndexMeta,
    ) -> Result<IndexMeta, CassieError> {
        let mut current = index.clone();
        if index.is_outdated() {
            crate::sql::definition_guard::index(index)?;
            // The rules of this version have bound it, and only the values that
            // it computes have changed. Binding it again would add casts, and a
            // statement would no longer find its expressions in the index.
            if index.definition_semantics_version >= IndexMeta::EVALUATED_VERSION {
                current.definition_semantics_version = index.current_definition_version();
                return Ok(current);
            }
            let schema = self
                .catalog
                .get_schema(&index.collection)
                .ok_or_else(|| CassieError::CollectionNotFound(index.collection.clone()))?;
            let row_schema = self.midge.row_schema(&index.collection)?;
            follow_renames(&mut current, &row_schema)?;
            // Earlier versions computed keys and conditions in UTC.
            let context = cassie_binder::BindingContext::unscoped(
                self.database_of(&index.collection),
                Vec::new(),
            );
            IndexDefinition::stored(&current)?
                .bind(&schema, &self.catalog, &context)?
                .store_in(&mut current)?;
        }
        Ok(current)
    }

    fn database_of(&self, collection: &str) -> String {
        RelationId::parse_canonical(collection).map_or_else(
            || self.default_database.clone(),
            |relation| relation.database,
        )
    }
}

fn report(index: &IndexMeta, reason: &str) {
    let table = local_name(&index.collection);
    let effect = if index.unique {
        "its table refuses new and changed rows; remove duplicate rows and run REINDEX, or drop the index"
    } else {
        "no query uses it; run REINDEX or drop the index"
    };
    tracing::warn!(index = %index.name, %table, %reason, %effect, "an index of an earlier version is not in use");
}

/// Gives each column that `index` computes with and the table no longer has the
/// name that the column got since. Earlier versions did not rename it there.
fn follow_renames(index: &mut IndexMeta, row_schema: &RowSchema) -> Result<(), CassieError> {
    for stored in index.expressions.iter_mut().chain(&mut index.predicate) {
        let expression = serde_json::from_str::<Expr>(stored)
            .map_err(|error| CassieError::Parse(format!("invalid index expression: {error}")))?;
        *stored = serde_json::to_string(&renamed(&expression, row_schema))
            .map_err(|error| CassieError::Parse(error.to_string()))?;
    }
    Ok(())
}

fn renamed(expression: &Expr, row_schema: &RowSchema) -> Expr {
    match expression {
        Expr::Column(name) if row_schema.active_field(name).is_none() => {
            Expr::Column(current_name(name, row_schema).unwrap_or(name).to_owned())
        }
        _ => expression.map_children(|child| renamed(child, row_schema)),
    }
}

/// The present name of the only column that ever was called `name`.
fn current_name<'a>(name: &str, row_schema: &'a RowSchema) -> Option<&'a str> {
    let mut known = row_schema
        .fields
        .iter()
        .filter(|field| field.name == name || field.aliases.iter().any(|alias| alias == name));
    let field = known.next()?;
    (known.next().is_none() && !field.retired).then_some(field.name.as_str())
}

#[cfg(test)]
#[path = "outdated_indexes_tests.rs"]
mod tests;
