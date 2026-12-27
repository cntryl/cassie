//! The element types of `ARRAY[...]` in `INSERT`, `UPDATE`, `DELETE` and `MERGE`.
//!
//! A write has expressions of its own and runs queries: that of its joined source,
//! the `WITH` queries that change data, and those of `SET (a, b) = (SELECT ...)`.
//! Each is bound here with the columns that it can name, so that an array holds the
//! same elements on every path to the column that stores it.

use super::super::boolean_bindings::{mutation_types, returning_types, source_types};
use super::super::function_casts::{item_reads_type, lower_item_types, lower_types, reads_type};
use super::super::{
    coalesce_results::ResultTypes, BindingContext, Catalog, Expr, HashMap, InsertSource,
    QuerySource, QueryStatement, SelectItem,
};
use super::{expression, is_constructed, items, select_inputs, statement_with_outer, Untyped};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, DeleteStatement, IdentifierPath, InsertConflictAction,
    InsertConflictClause, InsertStatement, MergeAction, MergeClause, MergeMatch, MergeStatement,
    MutationSource, ReturningAliases, RowSubqueryAssignment, UpdateStatement,
};
use crate::types::{DataType, Schema};
use cassie_runtime::CassieError;

/// Where a write is bound.
pub(super) struct Scope<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) context: &'a BindingContext,
    pub(super) parameters: &'a [i32],
    pub(super) ctes: &'a HashMap<String, Schema>,
    pub(super) outer: Option<&'a ResultTypes>,
    /// The elements that the statement leaves alone where no column decides it.
    pub(super) untyped: Untyped,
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
                self.untyped,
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
        let mut types = mutation_types(
            (&update.table, update.alias.as_deref(), update.from.as_ref()),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        types.untyped = self.untyped;
        self.assigned(&mut update.assignments, &update.table, &mut types)?;
        self.values(&mut update.filter, &types)?;
        self.row_queries(&mut update.row_subqueries, &types)?;
        let images = (&update.table, update.returning_aliases.as_ref(), false);
        self.returning(&mut update.returning, types, images)
    }

    fn delete(&self, delete: &mut DeleteStatement) -> Result<(), CassieError> {
        self.bodies(&mut delete.ctes)?;
        self.source(delete.using.as_mut())?;
        let mut types = mutation_types(
            (
                &delete.table,
                delete.alias.as_deref(),
                delete.using.as_ref(),
            ),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        types.untyped = self.untyped;
        self.values(&mut delete.filter, &types)?;
        let images = (&delete.table, delete.returning_aliases.as_ref(), false);
        self.returning(&mut delete.returning, types, images)
    }

    fn merge(&self, merge: &mut MergeStatement) -> Result<(), CassieError> {
        self.bodies(&mut merge.ctes)?;
        self.source(Some(&mut merge.source))?;
        let mut types = mutation_types(
            (&merge.table, merge.alias.as_deref(), Some(&merge.source)),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        types.untyped = Untyped::KEPT;
        // A source row without a target row has no column of the target.
        let mut unmatched =
            source_types(&merge.source, self.catalog, self.context, self.parameters)?;
        unmatched.untyped = Untyped::KEPT;
        self.values([&mut merge.on], &types)?;
        for clause in &mut merge.clauses {
            let types = if clause.kind == MergeMatch::NotMatchedByTarget {
                &mut unmatched
            } else {
                &mut types
            };
            self.values(&mut clause.condition, types)?;
            match &mut clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    self.assigned(assignments, &merge.table, types)?;
                    self.row_queries(row_subqueries, types)?;
                }
                MergeAction::Insert {
                    columns, values, ..
                } => self.inserted(columns, values, &merge.table, types)?,
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        let images = (&merge.table, merge.returning_aliases.as_ref(), true);
        self.returning(&mut merge.returning, types, images)
    }

    fn table_types(&self, table: &IdentifierPath) -> Result<ResultTypes, CassieError> {
        let mut types = ResultTypes::for_source_with_parameters(
            &QuerySource::Collection(table.clone()),
            &[],
            self.catalog,
            self.context,
            self.parameters,
        )?;
        types.untyped = self.untyped;
        Ok(types)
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
                    Untyped::KEPT,
                )?;
            }
        }
        Ok(())
    }

    /// The query that reads the joined source. No column of the target tells the type of
    /// an element there, so one of unknown type keeps its value (#2604).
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
            Untyped::KEPT,
        )
    }

    fn values<'e>(
        &self,
        values: impl IntoIterator<Item = &'e mut Expr>,
        types: &ResultTypes,
    ) -> Result<(), CassieError> {
        for value in values {
            expression(value, types, self.catalog, self.context, self.parameters)?;
            lower_types(value, types)?;
        }
        Ok(())
    }

    /// The values that an `UPDATE` or `MERGE` assigns to columns.
    fn assigned(
        &self,
        assignments: &mut [(String, Expr)],
        table: &IdentifierPath,
        types: &mut ResultTypes,
    ) -> Result<(), CassieError> {
        let schema = self.catalog.get_schema(table);
        for (name, value) in assignments {
            let field = schema
                .iter()
                .flat_map(|schema| &schema.fields)
                .find(|field| field.name == *name);
            self.value(value, field.map(|field| &field.data_type), types)?;
        }
        Ok(())
    }

    /// The values of a new row of `MERGE`. Without a list of columns they are in the
    /// order of the table.
    fn inserted(
        &self,
        columns: &[String],
        values: &mut Option<Vec<Expr>>,
        table: &IdentifierPath,
        types: &mut ResultTypes,
    ) -> Result<(), CassieError> {
        let schema = self.catalog.get_schema(table);
        let fields = schema
            .as_ref()
            .map_or(&[][..], |schema| schema.fields.as_slice());
        for (index, value) in values.iter_mut().flatten().enumerate() {
            let field = match columns.get(index) {
                Some(name) => fields.iter().find(|field| field.name == *name),
                None => fields.get(index),
            };
            self.value(value, field.map(|field| &field.data_type), types)?;
        }
        Ok(())
    }

    /// An array that is stored follows the rule for its column.
    fn value(
        &self,
        value: &mut Expr,
        column: Option<&DataType>,
        types: &mut ResultTypes,
    ) -> Result<(), CassieError> {
        let stated = types.untyped;
        if let Some(column) = column.filter(|_| is_constructed(value)) {
            types.untyped = stated.of_column(column);
        }
        let bound = self.values([value], types);
        types.untyped = stated;
        bound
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
                Untyped::KEPT,
            )?;
        }
        Ok(())
    }

    fn returning(
        &self,
        returning: &mut [SelectItem],
        types: ResultTypes,
        images: (&IdentifierPath, Option<&ReturningAliases>, bool),
    ) -> Result<(), CassieError> {
        if !returning.iter().any(item_needed) {
            return Ok(());
        }
        let types = returning_types(types, images, self.catalog)?;
        items(
            returning,
            &types,
            self.catalog,
            self.context,
            self.parameters,
        )?;
        for item in returning {
            lower_item_types(item, &types)?;
        }
        Ok(())
    }
}

/// Whether `expr` has an array to bind or a `pg_typeof` to resolve.
fn expression_needed(expr: &Expr) -> bool {
    super::expression_needed(expr) || reads_type(expr)
}

fn item_needed(item: &SelectItem) -> bool {
    super::item_needed(item) || item_reads_type(item)
}

/// Whether a write, or a query that it runs, holds an array to bind or a
/// `pg_typeof` to resolve.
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
                || update.filter.iter().any(expression_needed),
        ),
        QueryStatement::Delete(delete) => (
            &delete.ctes,
            delete.using.as_ref(),
            &delete.returning,
            delete.filter.iter().any(expression_needed),
        ),
        QueryStatement::Merge(merge) => (
            &merge.ctes,
            Some(&merge.source),
            &merge.returning,
            expression_needed(&merge.on) || merge.clauses.iter().any(clause_needed),
        ),
        _ => return false,
    };
    own || ctes.iter().any(super::cte_needed)
        || source.is_some_and(|source| {
            source
                .query
                .as_deref()
                .map_or_else(|| super::source_needed(&source.source), super::needed)
        })
        || returning.iter().any(item_needed)
}

fn insert_needed(source: &InsertSource) -> bool {
    match source {
        InsertSource::Values(rows) => rows.iter().flatten().any(expression_needed),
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
                || filter.iter().any(expression_needed)
        }
        InsertConflictAction::DoNothing => false,
    }
}

fn clause_needed(clause: &MergeClause) -> bool {
    clause.condition.iter().any(expression_needed)
        || match &clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => assignments_needed(assignments, row_subqueries),
            MergeAction::Insert { values, .. } => values.iter().flatten().any(expression_needed),
            MergeAction::Delete | MergeAction::DoNothing => false,
        }
}

fn assignments_needed(assignments: &[(String, Expr)], rows: &[RowSubqueryAssignment]) -> bool {
    assignments
        .iter()
        .any(|(_, value)| expression_needed(value))
        || rows.iter().any(|row| super::statement_needed(&row.query))
}
