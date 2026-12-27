//! Lower the JOIN USING name scope without discarding either physical input.

pub(in crate::sql::binder) use super::relation_row::lower_join_condition;

use super::super::{inference, BindingContext, DataType, Expr, HashMap, QuerySource, Schema};
use super::{namespaces, Catalog, ColumnIdentifierPath, CteScope, SelectItem, SelectStatement};
use crate::sql::ast::{BinaryOp, CastIdentity, FunctionCall, JoinKind};
use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;
use std::collections::HashSet;

#[derive(Clone)]
struct VisibleColumn {
    name: String,
    value: Expr,
    data_type: DataType,
    merged: bool,
    /// The name of the `USING` join that alone gives this column.
    join_name: Option<String>,
}

struct UsingScope<'a, 'b> {
    catalog: &'a Catalog,
    scope: &'a CteScope<'b>,
    ctes: HashMap<String, Schema>,
    functions: HashMap<String, crate::catalog::FunctionMeta>,
}

impl<'a, 'b> UsingScope<'a, 'b> {
    fn new(catalog: &'a Catalog, scope: &'a CteScope<'b>, context: &BindingContext) -> Self {
        let ctes = scope
            .iter()
            .map(|(name, binding)| {
                (
                    name.clone(),
                    Schema {
                        fields: binding.row_fields.clone(),
                    },
                )
            })
            .collect();
        let functions = crate::catalog::function_resolution::functions_for_scope(
            &catalog.list_functions(),
            &context.database,
            &context.search_path,
            context.scopes_database_objects(),
        );
        Self {
            catalog,
            scope,
            ctes,
            functions,
        }
    }

    fn visible(&self, source: &QuerySource) -> Result<Vec<VisibleColumn>, CassieError> {
        self.visible_with_outer(source, None)
    }

    fn visible_with_outer(
        &self,
        source: &QuerySource,
        outer: Option<&Schema>,
    ) -> Result<Vec<VisibleColumn>, CassieError> {
        if let QuerySource::Join {
            left,
            right,
            kind,
            using,
            ..
        } = source
        {
            let right_scope = self.right_scope(left, right, outer)?;
            let left = self.visible_with_outer(left, outer)?;
            let right = self.visible_with_outer(right, right_scope.as_ref().or(outer))?;
            let mut columns = join_columns(left, right, *kind, &using.columns)?;
            if let Some(name) = &using.alias {
                let mut named = columns[..using.columns.len()].to_vec();
                for column in &mut named {
                    column.join_name = Some(name.clone());
                }
                columns.append(&mut named);
            }
            return Ok(columns);
        }
        let schema = inference::infer_source_output(
            source,
            self.catalog,
            &self.ctes,
            &self.functions,
            self.scope.declared_oids,
            outer,
        )?;
        let mut spaces = Vec::new();
        namespaces(source, self.catalog, self.scope, &mut spaces)?;
        if spaces.is_empty() {
            return Ok(schema
                .fields
                .into_iter()
                .map(|field| {
                    let name = ColumnIdentifierPath::stored_field_key(&field.name);
                    VisibleColumn {
                        value: Expr::Column(name.clone()),
                        name,
                        data_type: field.data_type,
                        merged: false,
                        join_name: None,
                    }
                })
                .collect());
        }
        let mut slots = Vec::new();
        super::expand_wildcard(&mut slots, &spaces, false, false);
        if slots.len() != schema.fields.len() {
            return Err(CassieError::Planner(
                "cannot resolve JOIN USING input column types".into(),
            ));
        }
        Ok(slots
            .into_iter()
            .zip(schema.fields)
            .map(|(slot, field)| {
                let SelectItem::Column {
                    name,
                    alias: Some(visible),
                } = slot
                else {
                    unreachable!("wildcard expansion emits labelled column slots");
                };
                VisibleColumn {
                    name: ColumnIdentifierPath::stored_field_key(&visible),
                    value: Expr::Column(name),
                    data_type: field.data_type,
                    merged: false,
                    join_name: None,
                }
            })
            .collect())
    }

    fn right_scope(
        &self,
        left: &QuerySource,
        right: &QuerySource,
        outer: Option<&Schema>,
    ) -> Result<Option<Schema>, CassieError> {
        if !lateral_source(right) {
            return Ok(None);
        }
        let mut lookup = inference::infer_source_schema_with_outer(
            left,
            self.catalog,
            &self.ctes,
            &self.functions,
            true,
            self.scope.declared_oids,
            outer,
        )?;
        inference::append_source_qualifiers(left, self.catalog, &self.ctes, &mut lookup)?;
        if let Some(outer) = outer {
            lookup.fields.extend(outer.fields.iter().cloned());
        }
        Ok(Some(lookup))
    }
}

pub(super) fn lateral_source(source: &QuerySource) -> bool {
    match source {
        QuerySource::Subquery { lateral, .. } | QuerySource::TableFunction { lateral, .. } => {
            *lateral
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            lateral_source(source)
        }
        _ => false,
    }
}

fn declared_name(name: &str) -> String {
    ColumnIdentifierPath::parse(name).map_or_else(|_| name.to_owned(), |path| path.declared_name())
}

fn key_column<'a>(
    columns: &'a [VisibleColumn],
    name: &str,
    input: &str,
) -> Result<&'a VisibleColumn, CassieError> {
    let mut matches = columns
        .iter()
        .filter(|column| column.name == name && column.join_name.is_none());
    let label = declared_name(name);
    let column = matches.next().ok_or_else(|| {
        DiagnosticError::new(
            "42703",
            format!("column \"{label}\" specified in USING clause does not exist in {input} table"),
        )
    })?;
    if matches.next().is_some() {
        return Err(DiagnosticError::new(
            "42702",
            format!("common column name \"{label}\" appears more than once in {input} table"),
        )
        .into());
    }
    Ok(column)
}

fn common_type(left: &DataType, right: &DataType, name: &str) -> Result<DataType, CassieError> {
    if left == right {
        return Ok(left.clone());
    }
    // PostgreSQL chooses the left type when string types implicitly coerce
    // in both directions. Distinct type or typmod inputs remove the typmod.
    if let Some((left, _)) = unbounded_string_type(left).zip(unbounded_string_type(right)) {
        return Ok(left);
    }
    cassie_binder::conditional::common_case_type(left.clone(), right.clone()).ok_or_else(|| {
        DiagnosticError::new(
            "42804",
            format!(
                "JOIN USING column \"{}\" has incompatible types {} and {}",
                declared_name(name),
                left.type_name(),
                right.type_name()
            ),
        )
        .into()
    })
}

const fn unbounded_string_type(data_type: &DataType) -> Option<DataType> {
    match data_type {
        DataType::Text => Some(DataType::Text),
        DataType::Varchar { .. } => Some(DataType::Varchar { length: None }),
        DataType::Char { .. } => Some(DataType::Char { length: None }),
        _ => None,
    }
}

fn merged_key(
    left: &VisibleColumn,
    right: &VisibleColumn,
    kind: JoinKind,
    name: &str,
) -> Result<VisibleColumn, CassieError> {
    let data_type = common_type(&left.data_type, &right.data_type, name)?;
    // A left join always exports the preserved left value. An INNER join can
    // reuse either equal input, and PostgreSQL prefers one that needs no cast.
    let common = |input: &VisibleColumn| {
        if input.data_type == data_type {
            input.value.clone()
        } else {
            Expr::Cast {
                expr: Box::new(input.value.clone()),
                data_type: data_type.clone(),
                source_type: Some(input.data_type.clone()),
                identity: CastIdentity::Scalar,
            }
        }
    };
    let value = match kind {
        // Either side may miss its row, so the key is the one that is there.
        JoinKind::Full => Expr::Function(Box::new(FunctionCall {
            name: "coalesce".into(),
            args: vec![common(left), common(right)],
            ..FunctionCall::default()
        })),
        JoinKind::Right => common(right),
        JoinKind::Inner if left.data_type != data_type && right.data_type == data_type => {
            common(right)
        }
        _ => common(left),
    };
    Ok(VisibleColumn {
        name: name.to_owned(),
        value,
        data_type,
        merged: true,
        join_name: None,
    })
}

fn join_columns(
    left: Vec<VisibleColumn>,
    right: Vec<VisibleColumn>,
    kind: JoinKind,
    keys: &[String],
) -> Result<Vec<VisibleColumn>, CassieError> {
    let mut joined = Vec::with_capacity(left.len() + right.len());
    for key in keys {
        joined.push(merged_key(
            key_column(&left, key, "left")?,
            key_column(&right, key, "right")?,
            kind,
            key,
        )?);
    }
    joined.extend(
        left.into_iter()
            .chain(right)
            .filter(|column| column.join_name.is_some() || !keys.contains(&column.name)),
    );
    Ok(joined)
}

fn binary(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

pub(in crate::sql::binder) fn lower_join(
    source: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let QuerySource::Join {
        left,
        right,
        on,
        using,
        ..
    } = source
    else {
        return Ok(());
    };
    if using.is_empty() && !contains(left) && !contains(right) {
        return Ok(());
    }
    let scope = UsingScope::new(catalog, scope, context);
    let right_scope = scope.right_scope(left, right, None)?;
    let left = scope.visible(left)?;
    let right = scope.visible_with_outer(right, right_scope.as_ref())?;
    if using.is_empty() {
        let columns = left.into_iter().chain(right).collect::<Vec<_>>();
        return rewrite(on, &columns, &scope);
    }
    let equalities = using
        .names()
        .map(|key| {
            Ok::<_, CassieError>(binary(
                key_column(&left, key, "left")?.value.clone(),
                BinaryOp::Eq,
                key_column(&right, key, "right")?.value.clone(),
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let count = equalities.len();
    *on = conjunction(&mut equalities.into_iter(), count);
    Ok(())
}

fn conjunction(terms: &mut impl Iterator<Item = Expr>, count: usize) -> Expr {
    if count == 1 {
        return terms.next().expect("one valid USING equality");
    }
    let left = count / 2;
    binary(
        conjunction(terms, left),
        BinaryOp::And,
        conjunction(terms, count - left),
    )
}

fn contains(source: &QuerySource) -> bool {
    match source {
        QuerySource::Join {
            left, right, using, ..
        } => !using.is_empty() || contains(left) || contains(right),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            contains(source)
        }
        _ => false,
    }
}

fn merged_reference(name: &str, columns: &[VisibleColumn]) -> Result<Option<Expr>, CassieError> {
    if crate::sql::projection_slot::ProjectionSlot::parse(name).is_some() {
        return Ok(None);
    }
    let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
    if path.is_qualified() {
        return named_reference(&path, columns);
    }
    let field = path.field_lookup_key();
    let Some(merged) = columns
        .iter()
        .find(|column| column.merged && column.join_name.is_none() && column.name == field)
    else {
        return Ok(None);
    };
    if columns.iter().any(|column| {
        column.name == field && column.join_name.is_none() && !std::ptr::eq(column, merged)
    }) {
        return Err(CassieError::AmbiguousColumn(name.to_owned()));
    }
    Ok(Some(merged.value.clone()))
}

/// The merged column that `path` names through the name of its `USING` join.
fn named_reference(
    path: &ColumnIdentifierPath,
    columns: &[VisibleColumn],
) -> Result<Option<Expr>, CassieError> {
    let mut named = named_columns(path, columns).peekable();
    if named.peek().is_none() {
        return Ok(None);
    }
    let field = path.field_lookup_key();
    named
        .find(|column| column.name == field)
        .map(|column| Some(column.value.clone()))
        .ok_or_else(|| {
            DiagnosticError::new(
                "42703",
                format!("column {} does not exist", path.display_name()),
            )
            .into()
        })
}

/// The columns of the `USING` join whose name qualifies `path`.
fn named_columns<'a>(
    path: &ColumnIdentifierPath,
    columns: &'a [VisibleColumn],
) -> impl Iterator<Item = &'a VisibleColumn> {
    let qualifier = path.namespace_qualifier();
    columns
        .iter()
        .filter(move |column| column.join_name.is_some() && column.join_name == qualifier)
}

/// Finds the common columns of each `NATURAL` join in `source`, in the order of
/// its left side. Without any it is a join of every row with every row.
pub(in crate::sql::binder) fn resolve_natural(
    source: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Join {
            left, right, using, ..
        } => {
            resolve_natural(left, catalog, scope, context)?;
            resolve_natural(right, catalog, scope, context)?;
            if !using.natural {
                return Ok(());
            }
            let scope = UsingScope::new(catalog, scope, context);
            let right_scope = scope.right_scope(left, right, None)?;
            let left = scope.visible(left)?;
            let right = scope.visible_with_outer(right, right_scope.as_ref())?;
            let is_common = |column: &&VisibleColumn| {
                column.join_name.is_none()
                    && right
                        .iter()
                        .any(|other| other.join_name.is_none() && other.name == column.name)
            };
            for column in left.iter().filter(is_common) {
                key_column(&left, &column.name, "left")?;
                using.columns.push(column.name.clone());
            }
            using.natural = false;
            Ok(())
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            resolve_natural(source, catalog, scope, context)
        }
        _ => Ok(()),
    }
}

fn rewrite(
    expr: &mut Expr,
    columns: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        if let Some(value) = merged_reference(name, columns)? {
            *expr = value;
        }
        return Ok(());
    }
    if let Expr::Exists(statement) = expr {
        return nested::statement(statement, columns, scope);
    }
    if let Expr::Subquery(subquery) = expr {
        nested::statement(&mut subquery.query, columns, scope)?;
    }
    expr.try_visit_children_mut(|child| rewrite(child, columns, scope))
}

fn projection(expr: Expr, alias: Option<String>) -> SelectItem {
    match expr {
        Expr::Column(name) => SelectItem::Column { name, alias },
        expr => SelectItem::Expr { expr, alias },
    }
}

fn lower_projection(
    select: &mut SelectStatement,
    columns: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
    expand_star: bool,
) -> Result<(), CassieError> {
    let mut items = Vec::new();
    for mut item in std::mem::take(&mut select.projection) {
        match &mut item {
            SelectItem::Wildcard if expand_star => {
                let shown = columns.iter().filter(|column| column.join_name.is_none());
                items.extend(shown.map(|column| {
                    projection(column.value.clone(), Some(declared_name(&column.name)))
                }));
                continue;
            }
            SelectItem::Wildcard => {}
            SelectItem::Column { name, .. }
                if ColumnIdentifierPath::is_qualified_wildcard(name) =>
            {
                let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
                let start = items.len();
                items.extend(named_columns(&path, columns).map(|column| {
                    projection(column.value.clone(), Some(declared_name(&column.name)))
                }));
                if items.len() > start {
                    continue;
                }
            }
            SelectItem::Column { name, alias } => {
                if let Some(value) = merged_reference(name, columns)? {
                    let alias = alias.take().or_else(|| Some(declared_name(name)));
                    item = projection(value, alias);
                }
            }
            SelectItem::Expr { expr, .. } => rewrite(expr, columns, scope)?,
            SelectItem::Function { function, .. } => {
                for arg in function.expressions_mut() {
                    rewrite(arg, columns, scope)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    rewrite(expr, columns, scope)?;
                }
            }
        }
        items.push(item);
    }
    select.projection = items;
    Ok(())
}

pub(in crate::sql::binder) fn lower_select(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if !contains(&select.source) {
        return Ok(());
    }
    let scope = UsingScope::new(catalog, scope, context);
    let columns = scope.visible(&select.source)?;
    lower_clauses(select, &columns, &scope, true)
}

/// Refuses a repeated name of a `USING` join in `source`, whose aliases are as
/// written.
pub(in crate::sql::binder) fn refuse_repeated_names(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    if !contains(source) {
        return Ok(());
    }
    let mut spaces = Vec::new();
    namespaces(source, catalog, scope, &mut spaces)?;
    check_join_names(source, &spaces, &mut HashSet::new())
}

/// Refuses a name in `USING (...) AS name` that a relation of `spaces` or
/// another join, one of `names`, has.
fn check_join_names(
    source: &QuerySource,
    spaces: &[super::Namespace],
    names: &mut HashSet<String>,
) -> Result<(), CassieError> {
    let QuerySource::Join {
        left, right, using, ..
    } = source
    else {
        return Ok(());
    };
    check_join_names(left, spaces, names)?;
    check_join_names(right, spaces, names)?;
    match &using.alias {
        Some(name)
            if spaces.iter().any(|space| space.is_called(name)) || !names.insert(name.clone()) =>
        {
            Err(super::scope::duplicate_name(name))
        }
        _ => Ok(()),
    }
}

fn lower_clauses(
    select: &mut SelectStatement,
    columns: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
    expand_star: bool,
) -> Result<(), CassieError> {
    let aliases = super::super::collect_projection_aliases(select);
    lower_projection(select, columns, scope, expand_star)?;
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        rewrite(expr, columns, scope)?;
    }
    // An output name comes first in these, also over a column of the source.
    for expr in select
        .order
        .iter_mut()
        .map(|order| &mut order.expr)
        .chain(&mut select.distinct_on)
    {
        if matches!(&*expr, Expr::Column(name)
            if aliases.contains(&ColumnIdentifierPath::reference_field_key(name)))
        {
            continue;
        }
        rewrite(expr, columns, scope)?;
    }
    Ok(())
}

#[path = "join_using/nested.rs"]
mod nested;

pub(in crate::sql::binder) fn lower_lateral(
    left: &QuerySource,
    right: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if !contains(left) || !lateral_source(right) {
        return Ok(());
    }
    let scope = UsingScope::new(catalog, scope, context);
    let columns = scope.visible(left)?;
    nested::lateral(right, &columns, &scope)
}
