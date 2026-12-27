//! Unqualified columns a joined mutation's target and source both declare.
//!
//! PostgreSQL rejects such a reference with 42702 wherever the target and the
//! source are in scope together: `WHERE`, `ON`, `WHEN` conditions, `SET`
//! values and `RETURNING`. The left side of `SET column = ...` always names a
//! target column and a `MERGE ... INSERT` value list sees only the source, so
//! neither is checked. A subquery keeps that ambiguity check unless its own
//! FROM scope declares the referenced column.

use super::super::boolean_contexts::resolve_nested_cte_sources;
use super::super::{
    resolve_relation_path, wildcard, BindingContext, Catalog, CollectionSchema,
    CommonTableExpression, Expr, FieldSchema, HashMap, HashSet, ParsedStatement, QuerySource,
    QueryStatement, SelectItem,
};
use crate::sql::ast::{IdentifierPath, MutationSourceField};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

/// What the names in the `FROM` of a subquery stand for: the `WITH` queries in
/// scope before the tables that the search path finds.
#[derive(Clone)]
pub(super) struct Relations<'a> {
    catalog: &'a Catalog,
    context: &'a BindingContext,
    /// The columns of the `WITH` queries in scope.
    queries: HashMap<String, Vec<FieldSchema>>,
}

impl<'a> Relations<'a> {
    pub(super) fn new(catalog: &'a Catalog, context: &'a BindingContext) -> Self {
        Self {
            catalog,
            context,
            queries: HashMap::new(),
        }
    }

    /// The relations that a query with its own `WITH` list sees.
    pub(super) fn within(&self, ctes: &[CommonTableExpression]) -> Self {
        let mut queries = self.queries.clone();
        let mut names = queries.keys().cloned().collect::<HashSet<_>>();
        let functions = HashMap::new();
        for cte in ctes {
            let mut resolved = cte.clone();
            // A name that does not resolve declares no column here; binding
            // the query reports it.
            let _ = resolve_nested_cte_sources(&mut resolved, &names, self.catalog, self.context);
            let fields = wildcard::cte_row_fields(&resolved, &queries, self.catalog, &functions)
                .unwrap_or_default();
            queries.insert(cte.name.clone(), fields);
            names.insert(cte.name.clone());
        }
        Self {
            catalog: self.catalog,
            context: self.context,
            queries,
        }
    }

    /// Whether `source` has a column with the lookup key `name`.
    pub(super) fn declares(&self, source: &QuerySource, name: &str) -> bool {
        match source {
            QuerySource::Collection(table) => self.relation_declares(table, name),
            QuerySource::Cte(query) => self
                .queries
                .get(query)
                .is_some_and(|fields| names_column(fields.iter().map(|field| &field.name), name)),
            QuerySource::Aliased { column_aliases, .. } if !column_aliases.is_empty() => {
                column_aliases
                    .iter()
                    .any(|field| field.eq_ignore_ascii_case(name))
            }
            QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
                self.declares(source, name)
            }
            QuerySource::Join { left, right, .. } => {
                self.declares(left, name) || self.declares(right, name)
            }
            QuerySource::Subquery { select, .. } => {
                let relations = self.within(&select.ctes);
                super::star_columns::declares(select, name, |relation| {
                    relations.declares(relation, name)
                })
            }
            _ => false,
        }
    }

    fn relation_declares(&self, table: &IdentifierPath, name: &str) -> bool {
        if let Some(fields) = crate::sql::cte_identity::reference_name(table)
            .and_then(|query| self.queries.get(query))
        {
            return names_column(fields.iter().map(|field| &field.name), name);
        }
        // The table that the search path finds, not any table of the name.
        resolve_relation_path(table, self.catalog, self.context)
            .ok()
            .and_then(|resolved| self.catalog.get_schema(&resolved))
            .is_some_and(|schema| names_column(schema.fields.iter().map(|field| &field.name), name))
    }
}

fn names_column<'fields>(mut fields: impl Iterator<Item = &'fields String>, name: &str) -> bool {
    fields.any(|field| {
        ColumnIdentifierPath::from_field_name(field)
            .lookup_key()
            .eq_ignore_ascii_case(name)
    })
}

/// Bare column names declared by both the target and a source relation.
pub(super) fn ambiguous_columns(
    schema: &CollectionSchema,
    source_fields: &[MutationSourceField],
) -> HashSet<String> {
    let target = schema
        .fields
        .iter()
        .map(|field| ColumnIdentifierPath::from_field_name(&field.name).lookup_key())
        .collect::<HashSet<_>>();
    source_fields
        .iter()
        .map(|field| field.column.clone())
        .filter(|column| target.contains(column))
        .collect()
}

/// Bare column names that two relations of the source declare. A `USING` join
/// reads its named columns as one.
pub(super) fn repeated_source_columns(
    source: &QuerySource,
    source_fields: &[MutationSourceField],
) -> HashSet<String> {
    let mut merged = HashSet::new();
    merged_columns(source, &mut merged);
    let mut holders = HashMap::<&str, &str>::new();
    source_fields
        .iter()
        .filter(|field| {
            *holders
                .entry(field.column.as_str())
                .or_insert(field.qualifier.as_str())
                != field.qualifier
        })
        .map(|field| field.column.clone())
        .filter(|column| !merged.contains(column))
        .collect()
}

fn merged_columns(source: &QuerySource, merged: &mut HashSet<String>) {
    match source {
        QuerySource::Join {
            left, right, using, ..
        } => {
            merged.extend(
                using
                    .names()
                    .map(|name| ColumnIdentifierPath::reference_field_key(name)),
            );
            merged_columns(left, merged);
            merged_columns(right, merged);
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            merged_columns(source, merged);
        }
        _ => {}
    }
}

/// Rejects an unqualified reference in `expr` that names an ambiguous column.
pub(super) fn check_expr(
    expr: &Expr,
    ambiguous: &HashSet<String>,
    relations: &Relations<'_>,
) -> Result<(), CassieError> {
    if ambiguous.is_empty() {
        return Ok(());
    }
    match expr {
        Expr::Column(name) => {
            let reference = ColumnIdentifierPath::parse(name).ok();
            match reference {
                Some(reference)
                    if !reference.is_qualified() && ambiguous.contains(&reference.lookup_key()) =>
                {
                    Err(CassieError::AmbiguousColumn(name.clone()))
                }
                _ => Ok(()),
            }
        }
        Expr::Exists(statement) => check_subquery(statement, ambiguous, relations),
        Expr::Subquery(subquery) => check_subquery(&subquery.query, ambiguous, relations),
        _ => expr.try_visit_children(|child| check_expr(child, ambiguous, relations)),
    }
}

pub(super) fn check_returning(
    items: &[SelectItem],
    ambiguous: &HashSet<String>,
    relations: &Relations<'_>,
) -> Result<(), CassieError> {
    for item in items {
        match item {
            SelectItem::Column { name, .. } => {
                check_expr(&Expr::Column(name.clone()), ambiguous, relations)?;
            }
            SelectItem::Expr { expr, .. } => check_expr(expr, ambiguous, relations)?,
            SelectItem::Function { function, .. } => {
                for arg in &function.args {
                    check_expr(arg, ambiguous, relations)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for argument in function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(&function.partition_by)
                    .chain(function.order_by.iter().map(|order| &order.expr))
                {
                    check_expr(argument, ambiguous, relations)?;
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    Ok(())
}

fn check_subquery(
    statement: &ParsedStatement,
    ambiguous: &HashSet<String>,
    relations: &Relations<'_>,
) -> Result<(), CassieError> {
    let QueryStatement::Select(select) = &statement.statement else {
        return Ok(());
    };
    let relations = &relations.within(&select.ctes);
    let remaining = ambiguous
        .iter()
        .filter(|name| !relations.declares(&select.source, name))
        .cloned()
        .collect();
    for item in &select.projection {
        match item {
            SelectItem::Column { name, .. } => {
                check_expr(&Expr::Column(name.clone()), &remaining, relations)?;
            }
            SelectItem::Expr { expr, .. } => check_expr(expr, &remaining, relations)?,
            SelectItem::Function { function, .. } => {
                for expression in function.expressions() {
                    check_expr(expression, &remaining, relations)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for argument in &function.args {
                    check_expr(argument, &remaining, relations)?;
                }
                if let Some(filter) = function.filter.as_deref() {
                    check_expr(filter, &remaining, relations)?;
                }
                for partition in &function.partition_by {
                    check_expr(partition, &remaining, relations)?;
                }
                for order in &function.order_by {
                    check_expr(&order.expr, &remaining, relations)?;
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expression in select
        .distinct_on
        .iter()
        .chain(select.filter.iter())
        .chain(&select.group_by)
        .chain(select.having.iter())
        .chain(select.order.iter().map(|order| &order.expr))
    {
        check_expr(expression, &remaining, relations)?;
    }
    check_source(&select.source, &remaining, relations)
}

fn check_source(
    source: &QuerySource,
    ambiguous: &HashSet<String>,
    relations: &Relations<'_>,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Join {
            left, right, on, ..
        } => {
            check_source(left, ambiguous, relations)?;
            check_source(right, ambiguous, relations)?;
            check_expr(on, ambiguous, relations)
        }
        QuerySource::Subquery { select, .. } => check_subquery_parts(select, ambiguous, relations),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            check_source(source, ambiguous, relations)
        }
        _ => Ok(()),
    }
}

fn check_subquery_parts(
    select: &crate::sql::ast::SelectStatement,
    ambiguous: &HashSet<String>,
    relations: &Relations<'_>,
) -> Result<(), CassieError> {
    let relations = &relations.within(&select.ctes);
    for expression in select
        .filter
        .iter()
        .chain(&select.group_by)
        .chain(select.having.iter())
        .chain(select.order.iter().map(|order| &order.expr))
    {
        check_expr(expression, ambiguous, relations)?;
    }
    check_source(&select.source, ambiguous, relations)
}
