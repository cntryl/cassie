//! Lower the JOIN USING name scope without discarding either physical input.

use super::super::{inference, BindingContext, DataType, Expr, HashMap, QuerySource, Schema};
use super::{
    namespaces, CassieError, Catalog, ColumnIdentifierPath, CteScope, SelectItem, SelectStatement,
};
use crate::app::DiagnosticError;
use crate::sql::ast::{BinaryOp, CastIdentity, JoinKind};

struct VisibleColumn {
    name: String,
    value: Expr,
    data_type: DataType,
    merged: bool,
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
        if let QuerySource::Join {
            left,
            right,
            kind,
            using,
            ..
        } = source
        {
            let left = self.visible(left)?;
            let right = self.visible(right)?;
            return join_columns(left, right, *kind, using);
        }
        let schema = inference::infer_source_output(
            source,
            self.catalog,
            &self.ctes,
            &self.functions,
            self.scope.declared_oids,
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
                }
            })
            .collect())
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
    let mut matches = columns.iter().filter(|column| column.name == name);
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
    match (left, right) {
        (DataType::Varchar { .. }, DataType::Varchar { .. }) => {
            Ok(DataType::Varchar { length: None })
        }
        (DataType::Char { .. }, DataType::Char { .. }) => Ok(DataType::Char { length: None }),
        _ => inference::common_case_type(left.clone(), right.clone()).ok_or_else(|| {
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
        }),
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
    let input =
        if kind == JoinKind::Inner && left.data_type != data_type && right.data_type == data_type {
            right
        } else {
            left
        };
    let value = if input.data_type == data_type {
        input.value.clone()
    } else {
        Expr::Cast {
            expr: Box::new(input.value.clone()),
            data_type: data_type.clone(),
            source_type: Some(input.data_type.clone()),
            identity: CastIdentity::Scalar,
        }
    };
    Ok(VisibleColumn {
        name: name.to_owned(),
        value,
        data_type,
        merged: true,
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
            .filter(|column| !keys.contains(&column.name)),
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
    let left = scope.visible(left)?;
    let right = scope.visible(right)?;
    if using.is_empty() {
        let columns = left.into_iter().chain(right).collect::<Vec<_>>();
        return rewrite(on, &columns);
    }
    let equalities = using
        .iter()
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
        return Ok(None);
    }
    let field = path.field_lookup_key();
    let Some(merged) = columns
        .iter()
        .find(|column| column.merged && column.name == field)
    else {
        return Ok(None);
    };
    if columns
        .iter()
        .any(|column| column.name == field && !std::ptr::eq(column, merged))
    {
        return Err(CassieError::AmbiguousColumn(name.to_owned()));
    }
    Ok(Some(merged.value.clone()))
}

fn rewrite(expr: &mut Expr, columns: &[VisibleColumn]) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        if let Some(value) = merged_reference(name, columns)? {
            *expr = value;
        }
        return Ok(());
    }
    expr.try_visit_children_mut(|child| rewrite(child, columns))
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
) -> Result<(), CassieError> {
    let mut items = Vec::new();
    for mut item in std::mem::take(&mut select.projection) {
        match &mut item {
            SelectItem::Wildcard => {
                items.extend(columns.iter().map(|column| {
                    projection(column.value.clone(), Some(declared_name(&column.name)))
                }));
                continue;
            }
            SelectItem::Column { name, alias } => {
                if let Some(value) = merged_reference(name, columns)? {
                    let alias = alias.take().or_else(|| Some(declared_name(name)));
                    item = projection(value, alias);
                }
            }
            SelectItem::Expr { expr, .. } => rewrite(expr, columns)?,
            SelectItem::Function { function, .. } => {
                for arg in function.expressions_mut() {
                    rewrite(arg, columns)?;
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
                    rewrite(expr, columns)?;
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
    let aliases = super::super::collect_projection_aliases(select);
    lower_projection(select, &columns)?;
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        rewrite(expr, &columns)?;
    }
    for order in &mut select.order {
        if matches!(&order.expr, Expr::Column(name)
            if aliases.contains(&ColumnIdentifierPath::reference_field_key(name)))
        {
            continue;
        }
        rewrite(&mut order.expr, &columns)?;
    }
    Ok(())
}
