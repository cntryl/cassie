//! Records each sublink's output type and checks its width after binding.
//!
//! Expression typing has no catalog access, so a scalar subquery's type is
//! inferred here, with the enclosing scope's fields visible to a correlated
//! body, and kept on the node. PostgreSQL rejects a sublink of the wrong
//! width while analysing the statement (SQLSTATE 42601), before any row runs.
use super::boolean_contexts::{
    resolve_nested_cte_sources, resolve_nested_source, resolve_nested_sources,
};
use super::inference::{
    append_source_qualifiers, infer_cte_schema, infer_expr_type, infer_select_schema_with_outer,
    infer_source_schema_with_outer,
};
use super::{
    BindingContext, Catalog, CteScope, DataType, Expr, HashMap, ParsedStatement, QuerySource,
    QueryStatement, Schema, SelectItem, SelectStatement,
};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, InsertConflictAction, InsertStatement, MergeAction,
    MergeStatement, SubqueryExpr, SubqueryKind,
};
use crate::sql::SubqueryExprWidthError;
use cassie_runtime::CassieError;

struct Scope<'a> {
    catalog: &'a Catalog,
    context: &'a BindingContext,
    functions: HashMap<String, crate::catalog::FunctionMeta>,
    /// The bound pass checks widths; the earlier pass only supplies types to
    /// the binder's own typing of the enclosing expressions.
    bound: bool,
}

/// Types every sublink before binding, so the binder's own expression typing
/// (such as a VALUES column's common type) sees them. Unresolved names are
/// left for the bound pass.
pub(super) fn annotate_unbound(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
) {
    let _ = annotate_with(statement, catalog, context, false);
}

pub(super) fn annotate(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    annotate_with(statement, catalog, context, true)
}

/// Types the sublinks of a derived table, whose names are bound by now, so that
/// the enclosing query sees the types of its columns.
pub(super) fn annotate_source(
    select: &mut SelectStatement,
    ctes: &CteScope<'_>,
    catalog: &Catalog,
    context: &BindingContext,
) {
    if has_sublink(select) {
        let ctes = ctes
            .iter()
            .map(|(name, cte)| {
                let fields = cte.row_fields.clone();
                (name.clone(), Schema { fields })
            })
            .collect();
        let _ = Scope::new(catalog, context, false).select(select, &ctes, None);
    }
}

/// `statement` with typed sublinks and types on the outer columns that a derived
/// table passes on, for a check that runs before binding and would take the
/// column of a derived table for text. `None` when there is nothing to type, or
/// the text of the statement has too few `SELECT`s to select from a selected
/// subquery.
pub(crate) fn typed_before_binding(
    statement: &ParsedStatement,
    catalog: &Catalog,
    context: impl FnOnce() -> BindingContext,
) -> Option<ParsedStatement> {
    let selects = statement
        .raw_sql
        .as_bytes()
        .windows(6)
        .filter(|word| word.eq_ignore_ascii_case(b"select"))
        .count();
    if selects < 3 {
        return None;
    }
    let context = context();
    let passed_on = super::typed_outer_refs(statement, catalog, &context);
    if !statement_has_sublink(&statement.statement) {
        return passed_on;
    }
    let mut typed = passed_on.unwrap_or_else(|| statement.clone());
    annotate_unbound(&mut typed, catalog, &context);
    Some(typed)
}

fn unknown_schema() -> Schema {
    Schema { fields: Vec::new() }
}

fn annotate_with(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    bound: bool,
) -> Result<(), CassieError> {
    if !statement_has_sublink(&statement.statement) {
        return Ok(());
    }
    Scope::new(catalog, context, bound).statement(&mut statement.statement, &HashMap::new(), None)
}

/// Sublinks are rare; a serialized scan avoids walking every clause twice.
fn has_sublink(node: &impl serde::Serialize) -> bool {
    serde_json::to_string(node).is_ok_and(|text| text.contains("{\"Subquery\":{\"kind\""))
}

fn statement_has_sublink(statement: &QueryStatement) -> bool {
    has_sublink(statement)
}

impl<'a> Scope<'a> {
    fn new(catalog: &'a Catalog, context: &'a BindingContext, bound: bool) -> Self {
        Self {
            catalog,
            context,
            functions: crate::catalog::function_resolution::functions_for_scope(
                &catalog.list_functions(),
                &context.database,
                &context.search_path,
                context.scopes_database_objects(),
            ),
            bound,
        }
    }

    fn statement(
        &self,
        statement: &mut QueryStatement,
        ctes: &HashMap<String, Schema>,
        outer: Option<&Schema>,
    ) -> Result<(), CassieError> {
        match statement {
            QueryStatement::Select(select) => self.select(select, ctes, outer),
            QueryStatement::Explain(explain) => {
                self.statement(&mut explain.statement.statement, ctes, outer)
            }
            QueryStatement::Insert(insert) => {
                let mut listed = ctes.clone();
                self.definitions(&mut insert.ctes, &mut listed)?;
                let ctes = &listed;
                let types = self.relation(&insert.table, insert.alias.as_deref());
                if let super::InsertSource::Values(rows) = &mut insert.source {
                    for expr in rows.iter_mut().flatten() {
                        self.expr(expr, ctes, &types)?;
                    }
                }
                if let super::InsertSource::Select(select) = &mut insert.source {
                    self.select(select, ctes, outer)?;
                }
                self.conflict(insert, ctes)?;
                self.items(&mut insert.returning, ctes, &types)
            }
            QueryStatement::Update(update) => {
                let mut listed = ctes.clone();
                self.definitions(&mut update.ctes, &mut listed)?;
                let ctes = &listed;
                let mut types = self.relation(&update.table, update.alias.as_deref());
                if let Some(from) = &mut update.from {
                    self.source(&mut from.source, ctes, None)?;
                    types
                        .fields
                        .extend(self.source_scope(&from.source, ctes, None).fields);
                }
                for (_, expr) in &mut update.assignments {
                    self.expr(expr, ctes, &types)?;
                }
                if let Some(filter) = &mut update.filter {
                    self.expr(filter, ctes, &types)?;
                }
                for assignment in &mut update.row_subqueries {
                    self.statement(&mut assignment.query.statement, ctes, Some(&types))?;
                }
                self.items(&mut update.returning, ctes, &types)
            }
            QueryStatement::Delete(delete) => {
                let mut listed = ctes.clone();
                self.definitions(&mut delete.ctes, &mut listed)?;
                let ctes = &listed;
                let mut types = self.relation(&delete.table, delete.alias.as_deref());
                if let Some(using) = &mut delete.using {
                    self.source(&mut using.source, ctes, None)?;
                    types
                        .fields
                        .extend(self.source_scope(&using.source, ctes, None).fields);
                }
                if let Some(filter) = &mut delete.filter {
                    self.expr(filter, ctes, &types)?;
                }
                self.items(&mut delete.returning, ctes, &types)
            }
            QueryStatement::Merge(merge) => self.merge(merge, ctes),
            _ => Ok(()),
        }
    }

    /// `ON CONFLICT DO UPDATE` sees the target row and the `excluded` one.
    fn conflict(
        &self,
        insert: &mut InsertStatement,
        ctes: &HashMap<String, Schema>,
    ) -> Result<(), CassieError> {
        let Some(clause) = &mut insert.on_conflict else {
            return Ok(());
        };
        let mut scope = self.relation(&insert.table, insert.alias.as_deref());
        let excluded = self.relation(&insert.table, Some("excluded"));
        scope.fields.extend(excluded.fields);
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut clause.action
        {
            for (_, expr) in assignments {
                self.expr(expr, ctes, &scope)?;
            }
            if let Some(filter) = filter {
                self.expr(filter, ctes, &scope)?;
            }
        }
        for assignment in &mut clause.update_row_subqueries {
            self.statement(&mut assignment.query.statement, ctes, Some(&scope))?;
        }
        Ok(())
    }

    /// `MERGE` names its target and its source together.
    fn merge(
        &self,
        merge: &mut MergeStatement,
        outer_ctes: &HashMap<String, Schema>,
    ) -> Result<(), CassieError> {
        if !has_sublink(merge) {
            return Ok(());
        }
        // The bound source carries the list it was bound over.
        let listed = match &mut merge.source.query {
            Some(query) => &mut query.ctes,
            None => &mut merge.ctes,
        };
        let mut ctes = outer_ctes.clone();
        self.definitions(listed, &mut ctes)?;
        self.source(&mut merge.source.source, &ctes, None)?;
        let mut scope = self.relation(&merge.table, merge.alias.as_deref());
        let source = self.source_scope(&merge.source.source, &ctes, None);
        scope.fields.extend(source.fields);
        self.expr(&mut merge.on, &ctes, &scope)?;
        for clause in &mut merge.clauses {
            if let Some(condition) = &mut clause.condition {
                self.expr(condition, &ctes, &scope)?;
            }
            match &mut clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    for (_, expr) in assignments {
                        self.expr(expr, &ctes, &scope)?;
                    }
                    for assignment in row_subqueries {
                        let query = &mut assignment.query.statement;
                        self.statement(query, &ctes, Some(&scope))?;
                    }
                }
                MergeAction::Insert { values, .. } => {
                    for expr in values.iter_mut().flatten() {
                        self.expr(expr, &ctes, &scope)?;
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        self.items(&mut merge.returning, &ctes, &scope)
    }

    /// Types the `WITH` queries of a list and adds their columns to `ctes`.
    fn definitions(
        &self,
        list: &mut [CommonTableExpression],
        ctes: &mut HashMap<String, Schema>,
    ) -> Result<(), CassieError> {
        for cte in list {
            match &mut cte.query {
                CteQuery::Simple(statement) => {
                    self.statement(&mut statement.statement, ctes, None)?;
                }
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.statement(&mut base.statement, ctes, None)?;
                    self.statement(&mut recursive.statement, ctes, None)?;
                }
            }
            let mut resolved = cte.clone();
            let names = ctes.keys().cloned().collect();
            let known =
                resolve_nested_cte_sources(&mut resolved, &names, self.catalog, self.context);
            let cte = if known.is_ok() { &resolved } else { &*cte };
            let schema = infer_cte_schema(cte, self.catalog, ctes, &self.functions);
            ctes.insert(
                cte.name.clone(),
                schema.unwrap_or_else(|_| unknown_schema()),
            );
        }
        Ok(())
    }

    fn relation(&self, table: &crate::sql::ast::IdentifierPath, alias: Option<&str>) -> Schema {
        let source = QuerySource::Collection(table.clone());
        let source = match alias {
            Some(alias) => QuerySource::Aliased {
                source: Box::new(source),
                alias: alias.to_string(),
                column_aliases: Vec::new(),
            },
            None => source,
        };
        self.source_scope(&source, &HashMap::new(), None)
    }

    fn source_scope(
        &self,
        source: &QuerySource,
        ctes: &HashMap<String, Schema>,
        outer: Option<&Schema>,
    ) -> Schema {
        let mut resolved = source.clone();
        let names = ctes.keys().cloned().collect();
        let source = match resolve_nested_source(&mut resolved, &names, self.catalog, self.context)
        {
            Ok(()) => &resolved,
            Err(_) => source,
        };
        let mut schema = infer_source_schema_with_outer(
            source,
            self.catalog,
            ctes,
            &self.functions,
            true,
            &[],
            outer,
        )
        .unwrap_or_else(|_| unknown_schema());
        let _ = append_source_qualifiers(source, self.catalog, ctes, &mut schema);
        let unqualified = infer_source_schema_with_outer(
            source,
            self.catalog,
            ctes,
            &self.functions,
            false,
            &[],
            outer,
        )
        .unwrap_or_else(|_| unknown_schema());
        schema.fields.extend(unqualified.fields);
        if let Some(outer) = outer {
            schema.fields.extend(outer.fields.iter().cloned());
        }
        schema
    }

    fn select(
        &self,
        select: &mut SelectStatement,
        outer_ctes: &HashMap<String, Schema>,
        outer: Option<&Schema>,
    ) -> Result<(), CassieError> {
        if !has_sublink(select) {
            return Ok(());
        }
        let mut ctes = outer_ctes.clone();
        self.definitions(&mut select.ctes, &mut ctes)?;
        self.source(&mut select.source, &ctes, outer)?;
        let scope = self.source_scope(&select.source, &ctes, outer);
        self.items(&mut select.projection, &ctes, &scope)?;
        for expr in select
            .filter
            .iter_mut()
            .chain(select.having.iter_mut())
            .chain(&mut select.group_by)
            .chain(&mut select.distinct_on)
            .chain(select.limit.iter_mut())
            .chain(select.offset.iter_mut())
            .chain(select.order.iter_mut().map(|order| &mut order.expr))
        {
            self.expr(expr, &ctes, &scope)?;
        }
        if let Some(set) = &mut select.set {
            self.select(&mut set.right, &ctes, outer)?;
        }
        Ok(())
    }

    fn source(
        &self,
        source: &mut QuerySource,
        ctes: &HashMap<String, Schema>,
        outer: Option<&Schema>,
    ) -> Result<(), CassieError> {
        match source {
            QuerySource::Aliased { source, .. } => self.source(source, ctes, outer),
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source, ctes, outer)?;
                let scope = outer.cloned().unwrap_or_else(unknown_schema);
                self.expr(rate, ctes, &scope)?;
                if let Some(seed) = repeatable {
                    self.expr(seed, ctes, &scope)?;
                }
                Ok(())
            }
            QuerySource::Subquery {
                select, lateral, ..
            } => self.select(select, ctes, if *lateral { outer } else { None }),
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left, ctes, outer)?;
                let mut joined = self.source_scope(left, ctes, outer);
                self.source(right, ctes, Some(&joined))?;
                joined
                    .fields
                    .extend(self.source_scope(right, ctes, outer).fields);
                self.expr(on, ctes, &joined)
            }
            QuerySource::TableFunction { function, .. } => {
                let scope = outer.cloned().unwrap_or_else(unknown_schema);
                for arg in function.expressions_mut() {
                    self.expr(arg, ctes, &scope)?;
                }
                Ok(())
            }
            QuerySource::Values { rows } => {
                let scope = outer.cloned().unwrap_or_else(unknown_schema);
                for expr in rows.iter_mut().flatten() {
                    self.expr(expr, ctes, &scope)?;
                }
                Ok(())
            }
            QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
        }
    }

    fn items(
        &self,
        items: &mut [SelectItem],
        ctes: &HashMap<String, Schema>,
        scope: &Schema,
    ) -> Result<(), CassieError> {
        for item in items {
            match item {
                SelectItem::Expr { expr, .. } => self.expr(expr, ctes, scope)?,
                SelectItem::Function { function, .. } => {
                    for arg in function.expressions_mut() {
                        self.expr(arg, ctes, scope)?;
                    }
                }
                SelectItem::WindowFunction { function, .. } => {
                    for arg in function
                        .args
                        .iter_mut()
                        .chain(function.filter.as_deref_mut())
                        .chain(&mut function.partition_by)
                    {
                        self.expr(arg, ctes, scope)?;
                    }
                    for order in &mut function.order_by {
                        self.expr(&mut order.expr, ctes, scope)?;
                    }
                }
                SelectItem::Wildcard | SelectItem::Column { .. } => {}
            }
        }
        Ok(())
    }

    fn expr(
        &self,
        expr: &mut Expr,
        ctes: &HashMap<String, Schema>,
        scope: &Schema,
    ) -> Result<(), CassieError> {
        match expr {
            Expr::Exists(statement) => {
                return self.statement(&mut statement.statement, ctes, Some(scope));
            }
            Expr::Subquery(subquery) => self.sublink(subquery, ctes, scope)?,
            _ => {}
        }
        expr.try_visit_children_mut(|child| self.expr(child, ctes, scope))
    }

    fn sublink(
        &self,
        subquery: &mut SubqueryExpr,
        ctes: &HashMap<String, Schema>,
        scope: &Schema,
    ) -> Result<(), CassieError> {
        let QueryStatement::Select(select) = &mut subquery.query.statement else {
            return Ok(());
        };
        self.select(select, ctes, Some(scope))?;
        // The body keeps its relation names as they are written until it runs.
        let mut resolved = select.clone();
        let names = ctes.keys().cloned().collect();
        let select = match resolve_nested_sources(&mut resolved, &names, self.catalog, self.context)
        {
            Ok(()) => &resolved,
            Err(_) => &*select,
        };
        // Prefer the available outer scope: a correlated projection may look
        // valid without it but then fall back to TEXT during schema inference.
        // Inner fields remain first in the lookup, so this also preserves
        // uncorrelated name resolution when an outer scope is present.
        let inferred = |outer| {
            infer_select_schema_with_outer(select, self.catalog, ctes, &self.functions, &[], outer)
        };
        let Ok(schema) = inferred(Some(scope)).or_else(|_| inferred(None)) else {
            return Ok(());
        };
        if self.bound && schema.fields.len() != subquery.required_width() {
            return Err(subquery.width_error(schema.fields.len()));
        }
        if matches!(subquery.kind, SubqueryKind::Scalar | SubqueryKind::Array) {
            subquery.data_type = schema.fields.first().map(|field| field.data_type.clone());
        }
        if let (SubqueryKind::Quantified { left, .. }, [field]) =
            (&subquery.kind, schema.fields.as_slice())
        {
            if let [left] = left.as_slice() {
                let left_type = infer_expr_type(left, scope, &self.functions, &[]);
                subquery.data_type = super::character_comparison::ignores_blanks(
                    left,
                    left_type.as_ref(),
                    &field.data_type,
                )
                .then_some(DataType::Char { length: None });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "subquery_types_tests.rs"]
mod tests;
