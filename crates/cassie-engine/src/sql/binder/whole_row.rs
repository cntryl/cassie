//! Whole-row references and `(expr).*` expansion (#828).
//!
//! Every table owns a row type named like the table. For a `SELECT` over one
//! table, a bare reference to the table's name (or alias) stands for the whole
//! row, `ROW(t.*)` expands to the table's columns and `(expr).*` expands to the
//! fields of a composite column or cast in the SELECT list. The pass rewrites
//! those forms into ordinary `ROW(...)` casts and field selections before
//! binding, so the rest of the engine only sees constructs it already handles.
use super::{BindingContext, Catalog, Expr, QuerySource, SelectItem, SelectStatement};
use crate::sql::ast::{
    CastIdentity, FunctionCall, ParsedStatement, QueryStatement, FIELD_ACCESS_ALL,
    FIELD_ACCESS_FUNCTION, ROW_CONSTRUCTOR_FUNCTION,
};
use crate::types::composite::CompositeRef;
use crate::types::DataType;
use cassie_runtime::CassieError;

#[path = "whole_row_returning.rs"]
mod returning;

/// The table a single-table SELECT reads and the name its row is referenced by.
struct RowScope {
    binding: String,
    row_type: CompositeRef,
    schema_types: Vec<(String, DataType)>,
    /// The names of a column list, which read the leading columns. The row
    /// keeps the names of the table.
    listed: Vec<String>,
}

fn scope_for(
    select: &SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<RowScope> {
    source_scope(&select.source, catalog, context)
}

fn source_scope(
    source: &QuerySource,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<RowScope> {
    let (path, alias, listed) = match source {
        QuerySource::Collection(path) => (path, None, &[][..]),
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => match source.as_ref() {
            QuerySource::Collection(path) => {
                (path, Some(alias.as_str()), column_aliases.as_slice())
            }
            _ => return None,
        },
        _ => return None,
    };
    let canonical = super::resolve_relation_name(path.as_str(), catalog, context).ok()?;
    // Reads never revalidate stored values, so the row type is unconstrained.
    let row_type =
        cassie_catalog::user_types::relation_row_type_unconstrained(catalog, &canonical)?;
    let schema_types = if let Some(view) = catalog.get_view(&canonical) {
        view.schema
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect()
    } else if let Some(materialized) = catalog
        .get_materialized_projection(&canonical)
        .and_then(|projection| projection.materialized)
    {
        materialized
            .output_schema
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect()
    } else {
        catalog
            .get_schema(&canonical)?
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect()
    };
    let binding = alias.map_or_else(
        || {
            crate::sql::ColumnIdentifierPath::stored_field_key(&crate::catalog::local_name(
                &canonical,
            ))
        },
        crate::sql::ColumnIdentifierPath::reference_field_key,
    );
    Some(RowScope {
        binding,
        row_type,
        listed: listed.to_vec(),
        schema_types,
    })
}

/// A row named inside a subquery uses qualified columns, so a column of the
/// inner SELECT cannot capture a field of the enclosing row.
pub(super) fn qualified_row(
    source: &QuerySource,
    name: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<Expr> {
    let scope = source_scope(source, catalog, context)?;
    if !scope.is_whole_row_name(name) {
        return None;
    }
    let fields = scope
        .column_names()
        .map(|field| Expr::Column(format!("{}.{field}", scope.binding)))
        .collect();
    Some(scope.row_value(fields))
}

pub(super) fn row_constructor(args: Vec<Expr>) -> Expr {
    Expr::Function(Box::new(FunctionCall {
        name: ROW_CONSTRUCTOR_FUNCTION.into(),
        args,
        ..FunctionCall::default()
    }))
}

impl RowScope {
    /// A scope that owns no table: nothing is a whole-row name.
    fn detached() -> Self {
        Self {
            binding: String::new(),
            row_type: CompositeRef::new(crate::types::composite::CompositeType {
                oid: 0,
                array_oid: 0,
                qualified_name: String::new(),
                name: String::new(),
                revision: 0,
                dropped_positions: Vec::new(),
                fields: Vec::new(),
            }),
            schema_types: Vec::new(),
            listed: Vec::new(),
        }
    }

    /// Expands a `(expr).*` item and leaves every other item unchanged.
    fn expand_item(&self, item: SelectItem) -> Result<Vec<SelectItem>, CassieError> {
        let expr = match &item {
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::Expr { expr, .. } => expr.clone(),
            _ => return Ok(vec![item]),
        };
        Ok(self.expand_all_fields(&expr)?.unwrap_or_else(|| vec![item]))
    }

    /// The name each column of the row is read by.
    fn column_names(&self) -> impl Iterator<Item = String> + '_ {
        self.row_type
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                self.listed.get(index).map_or_else(
                    || crate::sql::ColumnIdentifierPath::stored_field_key(&field.name),
                    |name| crate::catalog::canonical_identifier_component(name),
                )
            })
    }

    /// A column called like the table makes the bare name a column reference.
    fn names_a_column(&self) -> bool {
        self.column_names().any(|name| name == self.binding)
    }

    fn columns(&self) -> Vec<Expr> {
        self.column_names().map(Expr::Column).collect()
    }

    fn whole_row(&self) -> Expr {
        self.row_value(self.columns())
    }

    fn row_value(&self, columns: Vec<Expr>) -> Expr {
        Expr::Cast {
            expr: Box::new(row_constructor(columns)),
            data_type: DataType::Composite(self.row_type.clone()),
            source_type: None,
            identity: CastIdentity::Scalar,
        }
    }

    fn is_whole_row_name(&self, name: &str) -> bool {
        self.matches_binding(name) && !self.names_a_column()
    }

    fn is_star_of_row(&self, name: &str) -> bool {
        name.strip_suffix(".*")
            .is_some_and(|prefix| self.matches_binding(prefix))
    }

    fn matches_binding(&self, name: &str) -> bool {
        crate::sql::ColumnIdentifierPath::parse(name)
            .is_ok_and(|path| !path.is_qualified() && path.field_lookup_key() == self.binding)
    }

    /// The composite type `expr` evaluates to, when it is evident from the schema.
    fn composite_of(&self, expr: &Expr) -> Option<CompositeRef> {
        match expr {
            Expr::Column(name) if self.is_whole_row_name(name) => Some(self.row_type.clone()),
            Expr::Column(name) => self
                .schema_types
                .iter()
                .find(|(field, _)| field.eq_ignore_ascii_case(name))
                .and_then(|(_, data_type)| match data_type {
                    DataType::Composite(descriptor) => Some(descriptor.clone()),
                    _ => None,
                }),
            Expr::Cast {
                data_type: DataType::Composite(descriptor),
                ..
            } => Some(descriptor.clone()),
            Expr::Function(function)
                if function.name.eq_ignore_ascii_case(FIELD_ACCESS_FUNCTION) =>
            {
                let [inner, Expr::StringLiteral(field)] = function.args.as_slice() else {
                    return None;
                };
                let owner = self.composite_of(inner)?;
                let index = owner.field_index(field)?;
                match &owner.fields[index].data_type {
                    DataType::Composite(descriptor) => Some(descriptor.clone()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn rewrite_fields(&self, fields: &mut Vec<Expr>) {
        let mut expanded = Vec::with_capacity(fields.len());
        for mut field in std::mem::take(fields) {
            if matches!(&field, Expr::Column(name) if self.is_star_of_row(name)) {
                expanded.extend(self.columns());
            } else {
                self.rewrite_expr(&mut field);
                expanded.push(field);
            }
        }
        *fields = expanded;
    }

    /// Replaces whole-row names and expands `ROW(t.*)` inside `expr`.
    fn rewrite_expr(&self, expr: &mut Expr) {
        match expr {
            Expr::Column(name) if self.is_whole_row_name(name) => {
                *expr = self.whole_row();
            }
            Expr::Column(name) if self.is_star_of_row(name) => {
                *expr = self.whole_row();
            }
            Expr::Function(function)
                if function.name.eq_ignore_ascii_case(ROW_CONSTRUCTOR_FUNCTION) =>
            {
                self.rewrite_fields(&mut function.args);
            }
            Expr::RowCompare(comparison) => {
                self.rewrite_fields(&mut comparison.left);
                self.rewrite_fields(&mut comparison.right);
            }
            other => {
                let _ = other.try_visit_children_mut::<()>(|child| {
                    self.rewrite_expr(child);
                    Ok(())
                });
            }
        }
    }

    /// Expands `(expr).*` into one field selection per field of its type.
    fn expand_all_fields(&self, expr: &Expr) -> Result<Option<Vec<SelectItem>>, CassieError> {
        let Expr::Function(function) = expr else {
            return Ok(None);
        };
        if !function.name.eq_ignore_ascii_case(FIELD_ACCESS_FUNCTION) {
            return Ok(None);
        }
        let [inner, Expr::StringLiteral(field)] = function.args.as_slice() else {
            return Ok(None);
        };
        if field != FIELD_ACCESS_ALL {
            return Ok(None);
        }
        let Some(descriptor) = self.composite_of(inner) else {
            return Err(cassie_runtime::DiagnosticError::new(
                "0A000",
                "(expression).* expansion is supported only for a column, table row or cast of a composite type"
                    .to_string(),
            )
            .into());
        };
        let mut inner = inner.clone();
        self.rewrite_expr(&mut inner);
        Ok(Some(
            descriptor
                .fields
                .iter()
                .map(|field| SelectItem::Expr {
                    expr: Expr::Function(Box::new(FunctionCall {
                        name: FIELD_ACCESS_FUNCTION.into(),
                        args: vec![inner.clone(), Expr::StringLiteral(field.name.clone())],
                        ..FunctionCall::default()
                    })),
                    alias: Some(field.name.clone()),
                })
                .collect(),
        ))
    }

    fn rewrite_item(&self, item: SelectItem) -> Result<Vec<SelectItem>, CassieError> {
        match item {
            SelectItem::Column { name, alias } if self.is_whole_row_name(&name) => {
                Ok(vec![SelectItem::Expr {
                    expr: self.whole_row(),
                    alias: Some(alias.unwrap_or(name)),
                }])
            }
            SelectItem::Function { function, alias } => {
                let expr = Expr::Function(Box::new(function.clone()));
                if let Some(items) = self.expand_all_fields(&expr)? {
                    return Ok(items);
                }
                let mut rewritten = expr.clone();
                self.rewrite_expr(&mut rewritten);
                Ok(vec![match rewritten {
                    Expr::Function(changed) if !same_call(&changed, &function) => {
                        SelectItem::Function {
                            function: *changed,
                            alias,
                        }
                    }
                    Expr::Function(_) => SelectItem::Function { function, alias },
                    other => SelectItem::Expr { expr: other, alias },
                }])
            }
            SelectItem::Expr { mut expr, alias } => {
                if let Some(items) = self.expand_all_fields(&expr)? {
                    return Ok(items);
                }
                self.rewrite_expr(&mut expr);
                Ok(vec![SelectItem::Expr { expr, alias }])
            }
            other => Ok(vec![other]),
        }
    }
}

fn same_call(left: &FunctionCall, right: &FunctionCall) -> bool {
    Expr::Function(Box::new(left.clone())).structurally_eq(&Expr::Function(Box::new(right.clone())))
}

/// Every table of `source` with the name its row is referenced by and its columns.
fn table_bindings(
    source: &QuerySource,
    catalog: &Catalog,
    context: &BindingContext,
    ctes: &[&str],
    out: &mut Vec<(String, Vec<String>)>,
) {
    let columns_of = |path: &crate::sql::IdentifierPath| {
        // Classify the actual source before catalog names or aliases are folded.
        // A qualified table remains a catalog source even beside a local CTE.
        if crate::sql::cte_identity::reference_name(path).is_some_and(|local| ctes.contains(&local))
        {
            return None;
        }
        let canonical = super::resolve_relation_name(path.as_str(), catalog, context).ok()?;
        let schema = catalog.get_schema(&canonical)?;
        Some((
            crate::catalog::local_name(&canonical),
            schema.fields.into_iter().map(|field| field.name).collect(),
        ))
    };
    match source {
        QuerySource::Collection(path) => {
            if let Some((name, columns)) = columns_of(path) {
                out.push((name.to_ascii_lowercase(), columns));
            }
        }
        QuerySource::Aliased { source, alias, .. } => {
            if let QuerySource::Collection(path) = source.as_ref() {
                if let Some((_, columns)) = columns_of(path) {
                    out.push((alias.to_ascii_lowercase(), columns));
                }
            }
        }
        QuerySource::TableSample { source, .. } => {
            table_bindings(source, catalog, context, ctes, out);
        }
        QuerySource::Join { left, right, .. } => {
            table_bindings(left, catalog, context, ctes, out);
            table_bindings(right, catalog, context, ctes, out);
        }
        _ => {}
    }
}

type Bindings = Vec<(String, Vec<String>)>;

/// Every alias given to a table of `source`.
fn aliases_of(source: &QuerySource, out: &mut Vec<String>) {
    match source {
        QuerySource::Aliased { source, alias, .. } => {
            out.push(alias.to_ascii_lowercase());
            aliases_of(source, out);
        }
        QuerySource::TableSample { source, .. } => aliases_of(source, out),
        QuerySource::Join { left, right, .. } => {
            aliases_of(left, out);
            aliases_of(right, out);
        }
        _ => {}
    }
}

/// A bare name is a whole-row reference when it names a table of this FROM
/// clause and no table of that clause has a column of the same name (a column
/// wins, as in PostgreSQL).
fn is_whole_row(bindings: &Bindings, name: &str) -> bool {
    bindings
        .iter()
        .any(|(binding, _)| name.eq_ignore_ascii_case(binding))
        && !bindings.iter().any(|(_, columns)| {
            columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(name))
        })
}

fn mentions_whole_row(expr: &Expr, bindings: &Bindings) -> bool {
    expr.any_descendant_or_self(&mut |node| {
        matches!(
            node,
            Expr::Column(name)
                if is_whole_row(bindings, name)
                    || bindings
                        .iter()
                        .any(|(binding, _)| name
                            .strip_suffix(".*")
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(binding)))
        )
    })
}

fn item_mentions_whole_row(item: &SelectItem, bindings: &Bindings) -> bool {
    match item {
        // A qualified projection star expands to separate columns, including
        // in each operand of a set operation.
        SelectItem::Column { name, .. } => is_whole_row(bindings, name),
        SelectItem::Function { function, .. } => {
            mentions_whole_row(&Expr::Function(Box::new(function.clone())), bindings)
        }
        SelectItem::Expr { expr, .. } => mentions_whole_row(expr, bindings),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(|expr| mentions_whole_row(expr, bindings)),
        SelectItem::Wildcard => false,
    }
}

/// The explicit output aliases of the SELECT list.
fn output_aliases(select: &SelectStatement) -> Vec<&str> {
    select
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::Column { alias, .. }
            | SelectItem::Function { alias, .. }
            | SelectItem::Expr { alias, .. }
            | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
            SelectItem::Wildcard => None,
        })
        .collect()
}

/// A bare name in `ORDER BY`, `DISTINCT ON` or `GROUP BY` that matches an output
/// alias names that output column, not the table's row (PostgreSQL resolves the
/// alias first for the first two and before the row for `GROUP BY`).
fn names_output_alias(expr: &Expr, aliases: &[&str]) -> bool {
    let Expr::Column(name) = expr else {
        return false;
    };
    aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name))
}

fn mentions_in_clauses(select: &SelectStatement, bindings: &Bindings) -> bool {
    let aliases = output_aliases(select);
    select
        .projection
        .iter()
        .any(|item| item_mentions_whole_row(item, bindings))
        || select
            .filter
            .iter()
            .chain(select.having.iter())
            .any(|expr| mentions_whole_row(expr, bindings))
        || select
            .group_by
            .iter()
            .chain(&select.distinct_on)
            .chain(select.order.iter().map(|order| &order.expr))
            .filter(|expr| !names_output_alias(expr, &aliases))
            .any(|expr| mentions_whole_row(expr, bindings))
}

fn unsupported_whole_row() -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "0A000",
        "a whole-row table reference is supported only in the projection, WHERE and ORDER BY of a single-table SELECT"
            .to_string(),
    )
    .into()
}

fn mentions_in_unsupported_clauses(select: &SelectStatement, bindings: &Bindings) -> bool {
    let aliases = output_aliases(select);
    // The rewrite covers `DISTINCT ON` of a single table.
    let distinct_on = if is_single_table(select, bindings) {
        &[][..]
    } else {
        select.distinct_on.as_slice()
    };
    select
        .group_by
        .iter()
        .chain(distinct_on)
        .filter(|expr| !names_output_alias(expr, &aliases))
        .chain(select.having.iter())
        .any(|expr| mentions_whole_row(expr, bindings))
        || select.projection.iter().any(|item| {
            // A window's arguments, PARTITION BY and ORDER BY are not rewritten.
            matches!(item, SelectItem::WindowFunction { .. })
                && item_mentions_whole_row(item, bindings)
        })
}

/// Whether every source of `source` is a plain table, so `table_bindings`
/// knows all columns in scope. A derived table, VALUES list or function source
/// may expose any column name, so a bare name is then left to the binder.
fn columns_all_known(source: &QuerySource) -> bool {
    match source {
        QuerySource::Collection(_) => true,
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            matches!(source.as_ref(), QuerySource::Collection(_))
        }
        QuerySource::Join { left, right, .. } => {
            columns_all_known(left) && columns_all_known(right)
        }
        _ => false,
    }
}

/// The tables `select` reads, without those shadowed by a CTE of `ctes`.
fn select_bindings(
    select: &SelectStatement,
    ctes: &[String],
    catalog: &Catalog,
    context: &BindingContext,
) -> Bindings {
    let mut bindings = Vec::new();
    if !columns_all_known(&select.source) {
        return bindings;
    }
    let cte_names = ctes
        .iter()
        .map(String::as_str)
        .chain(select.ctes.iter().map(|cte| cte.name.as_str()))
        .collect::<Vec<_>>();
    table_bindings(&select.source, catalog, context, &cte_names, &mut bindings);
    bindings
}

fn is_single_table(select: &SelectStatement, bindings: &Bindings) -> bool {
    bindings.len() == 1
        && matches!(
            &select.source,
            QuerySource::Collection(_) | QuerySource::Aliased { .. }
        )
}

/// Whether `select` or one of its set-operation branches uses a whole-row
/// reference in a position the rewrite cannot cover. Each select is judged
/// against its own FROM clause.
fn has_unsupported_whole_row(
    select: &SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> bool {
    let ctes: Vec<String> = select.ctes.iter().map(|cte| cte.name.clone()).collect();
    let mut current = select;
    loop {
        let mut bindings = select_bindings(current, &ctes, catalog, context);
        if !is_single_table(current, &bindings) {
            // Alias lowering resolves an aliased table's row within a join.
            let mut aliases = Vec::new();
            aliases_of(&current.source, &mut aliases);
            bindings.retain(|(binding, _)| !aliases.iter().any(|alias| alias == binding));
        }
        let unsupported = if std::ptr::eq(current, select)
            && (select.set.is_none() || is_single_table(current, &bindings))
        {
            mentions_in_unsupported_clauses(current, &bindings)
        } else {
            mentions_in_clauses(current, &bindings)
        };
        if unsupported {
            return true;
        }
        match &current.set {
            Some(set) => current = &set.right,
            None => return false,
        }
    }
}

/// Rewrites whole-row forms of a top-level single-table `SELECT`, and rejects
/// the shapes it cannot cover instead of letting them fail as a missing column.
///
/// A CTE named like the table or alias shadows it: nothing is rewritten.
///
/// # Errors
///
/// Returns SQLSTATE `0A000` for a `(expr).*` whose type is not evident and for
/// a bare table reference in a join, set operation, `GROUP BY` or `HAVING`.
pub(super) fn rewrite(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    returning::rewrite(&mut statement.statement, catalog, context)?;
    let QueryStatement::Select(select) = &mut statement.statement else {
        return Ok(());
    };
    if has_unsupported_whole_row(select, catalog, context) {
        return Err(unsupported_whole_row());
    }
    let ctes: Vec<String> = select.ctes.iter().map(|cte| cte.name.clone()).collect();
    let bindings = select_bindings(select, &ctes, catalog, context);
    let scope = if is_single_table(select, &bindings) {
        scope_for(select, catalog, context)
    } else {
        None
    };
    let Some(scope) = scope else {
        // No table row to name: only `(CAST).*` in the SELECT list can expand.
        let detached = RowScope::detached();
        let items = std::mem::take(&mut select.projection);
        let mut expanded = Vec::with_capacity(items.len());
        for item in items {
            expanded.extend(detached.expand_item(item)?);
        }
        select.projection = expanded;
        return Ok(());
    };
    let aliased_orders: Vec<bool> = {
        let aliases = output_aliases(select);
        select
            .order
            .iter()
            .map(|order| names_output_alias(&order.expr, &aliases))
            .collect()
    };
    let aliased_keys: Vec<bool> = {
        let aliases = output_aliases(select);
        select
            .distinct_on
            .iter()
            .map(|key| names_output_alias(key, &aliases))
            .collect()
    };
    let items = std::mem::take(&mut select.projection);
    let mut rewritten = Vec::with_capacity(items.len());
    for item in items {
        rewritten.extend(scope.rewrite_item(item)?);
    }
    select.projection = rewritten;
    if let Some(filter) = &mut select.filter {
        scope.rewrite_expr(filter);
    }
    for (order, aliased) in select.order.iter_mut().zip(aliased_orders) {
        if !aliased {
            scope.rewrite_expr(&mut order.expr);
        }
    }
    for (key, aliased) in select.distinct_on.iter_mut().zip(aliased_keys) {
        if !aliased {
            scope.rewrite_expr(key);
        }
    }
    Ok(())
}
