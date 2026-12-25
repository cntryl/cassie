//! The conversions of what a query gives to the columns of a write.
//!
//! `INSERT ... SELECT` and `SET (a, b) = (SELECT ...)` store the values of a query.
//! `PostgreSQL` converts them above the finished query, which sorts, compares and
//! limits its rows by the values as they are. So a cast is not written into the
//! query, but recorded beside it for the executor.

use super::array_assignment::{conversion, is_declared, reads_relations};
use super::assignment_casts;
use super::boolean_bindings::mutation_types;
use super::boolean_contexts::resolve_nested_sources;
use super::coalesce_results::ResultTypes;
use super::inference::infer_select_schema_with_outer;
use super::{
    BindingContext, Catalog, CollectionSchema, DataType, Expr, HashMap, InsertSource, QuerySource,
    QueryStatement, SelectItem, SelectStatement,
};
use crate::sql::ast::{
    AssignedCast, CommonTableExpression, CteQuery, IdentifierPath, InsertStatement, MergeAction,
    MergeStatement, RowSubqueryAssignment, UpdateStatement,
};
use cassie_runtime::CassieError;

/// Where a statement is bound.
pub(super) struct Place<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) context: &'a BindingContext,
    pub(super) parameters: &'a [i32],
}

impl Place<'_> {
    /// Records the conversions of each write in `statement`.
    pub(super) fn record(&self, statement: &mut QueryStatement) -> Result<(), CassieError> {
        match statement {
            QueryStatement::Select(select) => self.bodies(&mut select.ctes),
            QueryStatement::Explain(explain) => self.record(&mut explain.statement.statement),
            QueryStatement::Insert(insert) => self.insert(insert),
            QueryStatement::Update(update) => self.update(update),
            QueryStatement::Delete(delete) => self.bodies(&mut delete.ctes),
            QueryStatement::Merge(merge) => self.merge(merge),
            _ => Ok(()),
        }
    }

    /// The `WITH` queries that change data.
    fn bodies(&self, ctes: &mut [CommonTableExpression]) -> Result<(), CassieError> {
        for cte in ctes {
            if let CteQuery::Simple(body) = &mut cte.query {
                self.record(&mut body.statement)?;
            }
        }
        Ok(())
    }

    fn insert(&self, insert: &mut InsertStatement) -> Result<(), CassieError> {
        self.bodies(&mut insert.ctes)?;
        if let InsertSource::Select(select) = &insert.source {
            let schema = self.schema(&insert.table)?;
            let targets: Vec<Option<&DataType>> = if insert.columns.is_empty() {
                let types = schema.fields.iter().map(|field| Some(&field.data_type));
                types.collect()
            } else {
                column_types(&schema, &insert.columns)
            };
            insert.casts = self.casts(select, None, &targets)?;
        }
        let Some(conflict) = &mut insert.on_conflict else {
            return Ok(());
        };
        if conflict.update_row_subqueries.is_empty() {
            return Ok(());
        }
        let types = ResultTypes::for_source_with_parameters(
            &QuerySource::Collection(insert.table.clone()),
            &[],
            self.catalog,
            self.context,
            self.parameters,
        )?
        .with_excluded_fields(&self.schema(&insert.table)?);
        self.rows(&mut conflict.update_row_subqueries, &insert.table, &types)
    }

    fn update(&self, update: &mut UpdateStatement) -> Result<(), CassieError> {
        self.bodies(&mut update.ctes)?;
        if update.row_subqueries.is_empty() {
            return Ok(());
        }
        let types = mutation_types(
            (&update.table, update.alias.as_deref(), update.from.as_ref()),
            self.catalog,
            self.context,
            self.parameters,
        )?;
        self.rows(&mut update.row_subqueries, &update.table, &types)
    }

    fn merge(&self, merge: &mut MergeStatement) -> Result<(), CassieError> {
        self.bodies(&mut merge.ctes)?;
        for clause in &mut merge.clauses {
            let MergeAction::Update { row_subqueries, .. } = &mut clause.action else {
                continue;
            };
            if row_subqueries.is_empty() {
                continue;
            }
            let types = mutation_types(
                (&merge.table, merge.alias.as_deref(), Some(&merge.source)),
                self.catalog,
                self.context,
                self.parameters,
            )?;
            self.rows(row_subqueries, &merge.table, &types)?;
        }
        Ok(())
    }

    /// Records the conversions of `SET (a, b) = (SELECT ...)` for a target row with
    /// the columns of `types`.
    fn rows(
        &self,
        rows: &mut [RowSubqueryAssignment],
        table: &IdentifierPath,
        types: &ResultTypes,
    ) -> Result<(), CassieError> {
        let schema = self.schema(table)?;
        for row in rows {
            if let QueryStatement::Select(select) = &row.query.statement {
                let targets = column_types(&schema, &row.columns);
                row.casts = self.casts(select, Some(types), &targets)?;
            }
        }
        Ok(())
    }

    fn schema(&self, table: &IdentifierPath) -> Result<CollectionSchema, CassieError> {
        self.catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_string()))
    }

    /// The conversions of the outputs of `select` for columns of the types
    /// `targets`.
    fn casts(
        &self,
        select: &SelectStatement,
        outer: Option<&ResultTypes>,
        targets: &[Option<&DataType>],
    ) -> Result<Vec<AssignedCast>, CassieError> {
        let ctes = outer.map_or_else(HashMap::new, |outer| outer.cte_schemas().clone());
        let names = ctes.keys().cloned().collect();
        let mut resolved = select.clone();
        // A query that cannot be typed is refused or converted where it runs.
        if resolve_nested_sources(&mut resolved, &names, self.catalog, self.context).is_err() {
            return Ok(Vec::new());
        }
        let functions = crate::catalog::function_resolution::functions_for_scope(
            &self.catalog.list_functions(),
            &self.context.database,
            &self.context.search_path,
            self.context.scopes_database_objects(),
        );
        let Ok(outputs) = infer_select_schema_with_outer(
            &resolved,
            self.catalog,
            &ctes,
            &functions,
            self.parameters,
            outer.map(ResultTypes::schema),
        ) else {
            return Ok(Vec::new());
        };
        if outputs.fields.len() != targets.len() {
            return Ok(Vec::new());
        }
        let origins = output_origins(select, outputs.fields.len()).ok_or_else(|| {
            CassieError::Planner("could not flatten INSERT/UPDATE SELECT outputs".to_string())
        })?;
        let are_declared = outer.is_none_or(ResultTypes::reads_relations)
            && reads_relations(&resolved.source, &|name| ctes.contains_key(name));
        let mut casts = Vec::new();
        for (output, ((field, target), origin)) in outputs
            .fields
            .into_iter()
            .zip(targets)
            .zip(origins)
            .enumerate()
        {
            let Some(target) = target else {
                continue;
            };
            let source = field.data_type;
            let is_certain = are_declared && origin.is_declared();
            let untyped_literal = origin.is_untyped_literal();
            if source == DataType::Null {
                continue;
            }
            if let Some(target_type) = conversion(&source, target, is_certain)? {
                casts.push(AssignedCast {
                    output,
                    source,
                    target: target_type,
                });
                continue;
            }
            let assignable = assignment_casts::assignable(&source, target);
            if !assignable && !untyped_literal {
                return Err(assignment_error(target, &source));
            }
            if untyped_literal
                || source != *target && !super::text_assignment::is_character(target) && assignable
            {
                casts.push(AssignedCast {
                    output,
                    source,
                    target: target.clone(),
                });
            }
        }
        Ok(casts)
    }
}

fn column_types<'s>(schema: &'s CollectionSchema, columns: &[String]) -> Vec<Option<&'s DataType>> {
    columns
        .iter()
        .map(|name| schema.fields.iter().find(|field| field.name == *name))
        .map(|field| field.map(|field| &field.data_type))
        .collect()
}

#[derive(Clone, Copy)]
enum OutputOrigin<'a> {
    Declared,
    Expression(&'a Expr),
    Function(&'a crate::sql::ast::FunctionCall),
    Window,
}

impl OutputOrigin<'_> {
    fn is_declared(self) -> bool {
        match self {
            Self::Declared => true,
            Self::Expression(expression) => is_declared(expression),
            Self::Function(function) => is_declared(&Expr::Function(Box::new(function.clone()))),
            Self::Window => false,
        }
    }

    fn is_untyped_literal(self) -> bool {
        matches!(self, Self::Expression(Expr::StringLiteral(_)))
    }
}

fn output_origins(select: &SelectStatement, output_count: usize) -> Option<Vec<OutputOrigin<'_>>> {
    let regular = select
        .projection
        .iter()
        .filter(|item| !matches!(item, SelectItem::Wildcard))
        .count();
    let wildcards = select.projection.len() - regular;
    let wildcard_width = if wildcards == 0 {
        0
    } else {
        output_count
            .checked_sub(regular)?
            .checked_div(wildcards)
            .filter(|_| (output_count - regular).is_multiple_of(wildcards))?
    };
    let mut origins = Vec::with_capacity(output_count);
    for item in &select.projection {
        match item {
            SelectItem::Wildcard => {
                origins.extend(std::iter::repeat_n(OutputOrigin::Declared, wildcard_width))
            }
            SelectItem::Column { .. } => origins.push(OutputOrigin::Declared),
            SelectItem::Expr { expr, .. } => origins.push(OutputOrigin::Expression(expr)),
            SelectItem::Function { function, .. } => origins.push(OutputOrigin::Function(function)),
            SelectItem::WindowFunction { .. } => origins.push(OutputOrigin::Window),
        }
    }
    (origins.len() == output_count).then_some(origins)
}

#[cfg(test)]
mod tests {
    use super::output_origins;
    use crate::sql::{ast::QueryStatement, parse_statement};

    #[test]
    fn should_flatten_wildcard_outputs_before_mapping_select_expressions() {
        // Arrange
        let parsed =
            parse_statement("SELECT *, '7', id FROM source").expect("valid SELECT statement");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let origins = output_origins(&select, 4).expect("two wildcard columns");

        // Assert
        assert!(origins[0].is_declared());
        assert!(origins[1].is_declared());
        assert!(origins[2].is_untyped_literal());
        assert!(origins[3].is_declared());
    }
}

fn assignment_error(target: &DataType, source: &DataType) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42804",
        format!(
            "column is of type {} but expression is of type {}",
            super::values::pg_name(target),
            super::values::pg_name(source)
        ),
    )
    .with_hint("You will need to rewrite or cast the expression.")
    .into()
}
