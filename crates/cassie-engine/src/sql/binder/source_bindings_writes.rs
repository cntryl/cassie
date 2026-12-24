//! The element types of `ARRAY[...]` in `INSERT`, `UPDATE`, `DELETE` and `MERGE`.
//!
//! A write has expressions of its own and runs queries: that of its joined source,
//! the `WITH` queries that change data, and those of `SET (a, b) = (SELECT ...)`.
//! Each is bound here with the columns that it can name, so that an array holds the
//! same elements on every path to the column that stores it.

use super::super::boolean_bindings::{mutation_types, row_image_fields, source_types};
use super::super::{
    coalesce_results::ResultTypes, BindingContext, Catalog, Expr, HashMap, InsertSource,
    QuerySource, QueryStatement, SelectItem,
};
use super::{expression, items, select_inputs, statement_with_outer};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, DeleteStatement, IdentifierPath, InsertConflictAction,
    InsertConflictClause, InsertStatement, MergeAction, MergeClause, MergeMatch, MergeStatement,
    MutationSource, ReturningAliases, RowSubqueryAssignment, UpdateStatement,
};
use crate::types::Schema;
use cassie_runtime::CassieError;

/// Where a write is bound.
pub(super) struct Scope<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) context: &'a BindingContext,
    pub(super) parameters: &'a [i32],
    pub(super) ctes: &'a HashMap<String, Schema>,
    pub(super) outer: Option<&'a ResultTypes>,
}

impl Scope<'_> {
    pub(super) fn bind(&self, statement: &mut QueryStatement) -> Result<(), CassieError> {
        if !needed(statement) {
            return Ok(());
        }
        match statement {
            QueryStatement::Insert(insert) => self.insert(insert),
            QueryStatement::Update(update) => self.update(update),
            QueryStatement::Delete(delete) => self.delete(delete),
            QueryStatement::Merge(merge) => self.merge(merge),
            _ => Ok(()),
        }
    }

    fn insert(&self, insert: &mut InsertStatement) -> Result<(), CassieError> {
        self.bodies(&mut insert.ctes)?;
        let types = self.table_types(&insert.table)?;
        match &mut insert.source {
            InsertSource::Values(rows) => self.values(rows.iter_mut().flatten(), &types)?,
            InsertSource::Select(select) => select_inputs(
                select,
                self.catalog,
                self.context,
                self.parameters,
                self.ctes,
                self.outer,
            )?,
        }
        if let Some(conflict) = &mut insert.on_conflict {
            if let InsertConflictAction::DoUpdate {
                assignments,
                filter,
            } = &mut conflict.action
            {
                let schema = self
                    .catalog
                    .get_schema(&insert.table)
                    .ok_or_else(|| CassieError::CollectionNotFound(insert.table.to_string()))?;
                let types = self
                    .table_types(&insert.table)?
                    .with_excluded_fields(&schema);
                let assigned = assignments.iter_mut().map(|(_, value)| value);
                self.values(assigned.chain(filter), &types)?;
                self.row_queries(&mut conflict.update_row_subqueries, &types)?;
            }
        }
        let images = (&insert.table, insert.returning_aliases.as_ref(), false);
        self.returning(&mut insert.returning, types, images)
    }

    fn update(&self, update: &mut UpdateStatement) -> Result<(), CassieError> {
        self.bodies(&mut update.ctes)?;
        self.source(update.from.as_mut())?;
        let types = mutation_types(
            (&update.table, update.alias.as_deref(), update.from.as_ref()),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        let assigned = update.assignments.iter_mut().map(|(_, value)| value);
        self.values(assigned.chain(&mut update.filter), &types)?;
        self.row_queries(&mut update.row_subqueries, &types)?;
        let images = (&update.table, update.returning_aliases.as_ref(), false);
        self.returning(&mut update.returning, types, images)
    }

    fn delete(&self, delete: &mut DeleteStatement) -> Result<(), CassieError> {
        self.bodies(&mut delete.ctes)?;
        self.source(delete.using.as_mut())?;
        let types = mutation_types(
            (
                &delete.table,
                delete.alias.as_deref(),
                delete.using.as_ref(),
            ),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        self.values(&mut delete.filter, &types)?;
        let images = (&delete.table, delete.returning_aliases.as_ref(), false);
        self.returning(&mut delete.returning, types, images)
    }

    fn merge(&self, merge: &mut MergeStatement) -> Result<(), CassieError> {
        self.bodies(&mut merge.ctes)?;
        self.source(Some(&mut merge.source))?;
        let types = mutation_types(
            (&merge.table, merge.alias.as_deref(), Some(&merge.source)),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        // A source row without a target row has no column of the target.
        let unmatched = source_types(&merge.source, self.catalog, self.context, self.parameters)?;
        self.values([&mut merge.on], &types)?;
        for clause in &mut merge.clauses {
            let types = if clause.kind == MergeMatch::NotMatchedByTarget {
                &unmatched
            } else {
                &types
            };
            self.values(&mut clause.condition, types)?;
            match &mut clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    self.values(assignments.iter_mut().map(|(_, value)| value), types)?;
                    self.row_queries(row_subqueries, types)?;
                }
                MergeAction::Insert { values, .. } => {
                    self.values(values.iter_mut().flatten(), types)?;
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        let images = (&merge.table, merge.returning_aliases.as_ref(), true);
        self.returning(&mut merge.returning, types, images)
    }

    fn table_types(&self, table: &IdentifierPath) -> Result<ResultTypes, CassieError> {
        ResultTypes::for_source_with_parameters(
            &QuerySource::Collection(table.clone()),
            &[],
            self.catalog,
            self.context,
            self.parameters,
        )
    }

    /// The `WITH` queries that change data, which run once from the list of the
    /// statement.
    fn bodies(&self, ctes: &mut [CommonTableExpression]) -> Result<(), CassieError> {
        for cte in ctes {
            if let CteQuery::Simple(body) = &mut cte.query {
                statement_with_outer(
                    body,
                    self.catalog,
                    self.context,
                    self.parameters,
                    self.ctes,
                    None,
                )?;
            }
        }
        Ok(())
    }

    /// The query that reads the joined source.
    fn source(&self, source: Option<&mut MutationSource>) -> Result<(), CassieError> {
        let Some(query) = source.and_then(|source| source.query.as_deref_mut()) else {
            return Ok(());
        };
        select_inputs(
            query,
            self.catalog,
            self.context,
            self.parameters,
            self.ctes,
            None,
        )
    }

    fn values<'e>(
        &self,
        values: impl IntoIterator<Item = &'e mut Expr>,
        types: &ResultTypes,
    ) -> Result<(), CassieError> {
        for value in values {
            expression(value, types, self.catalog, self.context, self.parameters)?;
        }
        Ok(())
    }

    fn row_queries(
        &self,
        rows: &mut [RowSubqueryAssignment],
        types: &ResultTypes,
    ) -> Result<(), CassieError> {
        for row in rows {
            statement_with_outer(
                &mut row.query,
                self.catalog,
                self.context,
                self.parameters,
                types.cte_schemas(),
                Some(types),
            )?;
        }
        Ok(())
    }

    /// `RETURNING` also names the columns of the row before and after the write.
    fn returning(
        &self,
        returning: &mut [SelectItem],
        types: ResultTypes,
        (table, aliases, merge): (&IdentifierPath, Option<&ReturningAliases>, bool),
    ) -> Result<(), CassieError> {
        if !returning.iter().any(super::item_needed) {
            return Ok(());
        }
        let schema = self
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_string()))?;
        let types = types.with_extra_fields(row_image_fields(&schema, aliases, merge));
        items(
            returning,
            &types,
            self.catalog,
            self.context,
            self.parameters,
        )
    }
}

/// Whether a write, or a query that it runs, holds an array to bind.
pub(super) fn needed(statement: &QueryStatement) -> bool {
    let (ctes, source, returning, own) = match statement {
        QueryStatement::Insert(insert) => (
            &insert.ctes,
            None,
            &insert.returning,
            insert_needed(&insert.source) || insert.on_conflict.iter().any(conflict_needed),
        ),
        QueryStatement::Update(update) => (
            &update.ctes,
            update.from.as_ref(),
            &update.returning,
            assignments_needed(&update.assignments, &update.row_subqueries)
                || update.filter.iter().any(super::expression_needed),
        ),
        QueryStatement::Delete(delete) => (
            &delete.ctes,
            delete.using.as_ref(),
            &delete.returning,
            delete.filter.iter().any(super::expression_needed),
        ),
        QueryStatement::Merge(merge) => (
            &merge.ctes,
            Some(&merge.source),
            &merge.returning,
            super::expression_needed(&merge.on) || merge.clauses.iter().any(clause_needed),
        ),
        _ => return false,
    };
    own || ctes.iter().any(super::cte_needed)
        || source
            .and_then(|source| source.query.as_deref())
            .is_some_and(super::needed)
        || returning.iter().any(super::item_needed)
}

fn insert_needed(source: &InsertSource) -> bool {
    match source {
        InsertSource::Values(rows) => rows.iter().flatten().any(super::expression_needed),
        InsertSource::Select(select) => super::needed(select),
    }
}

fn conflict_needed(conflict: &InsertConflictClause) -> bool {
    match &conflict.action {
        InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } => {
            assignments_needed(assignments, &conflict.update_row_subqueries)
                || filter.iter().any(super::expression_needed)
        }
        InsertConflictAction::DoNothing => false,
    }
}

fn clause_needed(clause: &MergeClause) -> bool {
    clause.condition.iter().any(super::expression_needed)
        || match &clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => assignments_needed(assignments, row_subqueries),
            MergeAction::Insert { values, .. } => {
                values.iter().flatten().any(super::expression_needed)
            }
            MergeAction::Delete | MergeAction::DoNothing => false,
        }
}

fn assignments_needed(assignments: &[(String, Expr)], rows: &[RowSubqueryAssignment]) -> bool {
    assignments
        .iter()
        .any(|(_, value)| super::expression_needed(value))
        || rows.iter().any(|row| super::statement_needed(&row.query))
}
