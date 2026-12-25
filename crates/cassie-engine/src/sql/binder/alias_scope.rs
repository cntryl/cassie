//! Allocate collision-free private row carriers before source references lower.
use super::{
    nested, ColumnIdentifierPath, Expr, Namespace, QuerySource, SelectItem, SelectStatement,
};
use crate::sql::ast::{CteQuery, QueryStatement};
use crate::sql::projection_slot::{self, ProjectionSlot};
use cassie_binder::aliases::NamespaceKind;
use cassie_runtime::CassieError;
use std::collections::{HashMap, HashSet};

pub(super) fn allocate(
    select: &mut SelectStatement,
    catalog: &super::Catalog,
    scope: &super::CteScope<'_>,
    context: &super::super::BindingContext,
) -> Result<(), CassieError> {
    let mut declared = Vec::new();
    let mut visible = HashSet::new();
    scope_names(&select.source, &mut declared, &mut visible)?;
    let mut alias_names = HashSet::new();
    for (name, _) in &declared {
        if !alias_names.insert(name)
            || visible
                .iter()
                .any(|table| crate::catalog::local_name(table) == *name)
        {
            return Err(duplicate_name(name));
        }
    }
    let mut occupied = HashSet::new();
    query_names(select, &mut occupied);
    if !declared
        .iter()
        .any(|(_, alias)| occupied.contains(&cassie_binder::aliases::qualifier(alias)))
    {
        return Ok(());
    }
    let mut spaces = Vec::new();
    let mut allocated = HashMap::new();
    for (name, alias) in declared {
        if !occupied.contains(&cassie_binder::aliases::qualifier(&alias)) {
            continue;
        }
        let mut counter = 0_usize;
        let carrier = loop {
            let candidate = format!("__cassie_bound_alias_{counter}");
            let row_key = cassie_binder::aliases::qualifier(&candidate);
            if !occupied.contains(&candidate) && !occupied.contains(&row_key) {
                occupied.insert(candidate.clone());
                occupied.insert(row_key);
                break candidate;
            }
            counter = counter.checked_add(1).ok_or_else(|| {
                CassieError::ResourceLimit("alias carrier allocation overflow".into())
            })?;
        };
        spaces.push(Namespace {
            name: name.clone(),
            qualifier: carrier.clone(),
            fields: Vec::new(),
            reserved_identity: false,
            identities: Vec::new(),
            hidden: Vec::new(),
            nullable: false,
            kind: NamespaceKind::QualifierOnly,
        });
        allocated.insert(name, carrier);
    }
    let mut scalar_names = HashSet::new();
    generated_column_names(&select.source, &mut scalar_names);
    column_names(&select.source, catalog, scope, context, &mut scalar_names);
    rename_source(&mut select.source, &allocated);
    rename_condition_rows(&mut select.source, &allocated, &scalar_names);
    rename_alias_references(select, &allocated, &scalar_names);
    // The fresh carriers no longer shadow original names at this scope; inner
    // scopes still shadow them according to the existing qualified-name laws.
    nested::query(select, &spaces)
}

pub(super) fn duplicate_name(name: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42712",
        format!("table name \"{name}\" specified more than once"),
    )
    .into()
}

/// The columns of the aliased relations, which win over an alias of their name.
/// The columns of a derived table are not known before it is bound.
fn column_names(
    source: &QuerySource,
    catalog: &super::Catalog,
    scope: &super::CteScope<'_>,
    context: &super::super::BindingContext,
    names: &mut HashSet<String>,
) {
    match source {
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } => {
            // The carrier is allocated before the source is bound. Use the
            // same search path here so a table of the same name in another
            // schema cannot turn a column into a whole-row reference.
            let resolved = match source.as_ref() {
                QuerySource::Collection(path)
                    if !crate::sql::cte_identity::reference_name(path)
                        .is_some_and(|name| scope.contains_key(name)) =>
                {
                    super::super::resolve_relation_path(path, catalog, context)
                        .ok()
                        .and_then(|name| crate::sql::ast::IdentifierPath::parse(&name).ok())
                        .map(QuerySource::Collection)
                }
                _ => None,
            };
            names.extend(
                super::columns(
                    resolved.as_ref().unwrap_or(source),
                    column_aliases,
                    catalog,
                    scope,
                )
                .into_iter()
                .flatten()
                .map(|(visible, _)| visible),
            );
        }
        QuerySource::TableSample { source, .. } => {
            column_names(source, catalog, scope, context, names);
        }
        QuerySource::Join { left, right, .. } => {
            column_names(left, catalog, scope, context, names);
            column_names(right, catalog, scope, context, names);
        }
        _ => {}
    }
}

fn generated_column_names(source: &QuerySource, names: &mut HashSet<String>) {
    match source {
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } if matches!(source.as_ref(),QuerySource::TableFunction { function,.. } if crate::sql::table_sources::is_generated(&function.name)) =>
        {
            names.extend(
                column_aliases
                    .iter()
                    .map(|name| ColumnIdentifierPath::reference_field_key(name)),
            );
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            generated_column_names(source, names);
        }
        QuerySource::Join { left, right, .. } => {
            generated_column_names(left, names);
            generated_column_names(right, names);
        }
        _ => {}
    }
}

/// `expr` with the private carriers in place of the aliases that it names.
fn with_carriers(
    expr: &Expr,
    aliases: &HashMap<String, String>,
    scalar_names: &HashSet<String>,
) -> Expr {
    if let Expr::Column(name) = expr {
        if let Some(carrier) = name
            .strip_suffix(".*")
            .and_then(|qualifier| aliases.get(qualifier))
        {
            return Expr::Column(format!("{carrier}.*"));
        }
        if !scalar_names.contains(&ColumnIdentifierPath::reference_field_key(name)) {
            if let Some(carrier) = aliases.get(name) {
                return Expr::Column(carrier.clone());
            }
        }
        if let Ok(path) = ColumnIdentifierPath::parse(name) {
            if let Some(qualifier) = path.namespace_qualifier() {
                if let Some(carrier) = aliases.get(&qualifier) {
                    return Expr::Column(format!("{carrier}.{}", path.field_lookup_key()));
                }
            }
        }
    }
    expr.map_children(|child| with_carriers(child, aliases, scalar_names))
}

/// The projected reference `name` with the private carrier in place of the
/// alias that qualifies it. A projection slot names its column the same way.
fn carried_reference(name: &str, aliases: &HashMap<String, String>) -> Option<String> {
    if let Some(slot) = ProjectionSlot::parse(name) {
        return carried_reference(slot.column, aliases)
            .map(|column| projection_slot::encode(&column, slot.occurrence));
    }
    let path = ColumnIdentifierPath::parse(name).ok()?;
    let carrier = aliases.get(&path.namespace_qualifier()?)?;
    Some(format!("{carrier}.{}", path.field_lookup_key()))
}

fn rename_alias_references(
    select: &mut SelectStatement,
    aliases: &HashMap<String, String>,
    scalar_names: &HashSet<String>,
) {
    let outputs = super::super::collect_projection_aliases(select);
    // An output has precedence over the row of a relation of its name.
    let names_output = |expr: &Expr| {
        matches!(expr, Expr::Column(name)
            if ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
                && outputs.contains(&ColumnIdentifierPath::reference_field_key(name)))
    };
    let rewrite = |expr: &mut Expr| *expr = with_carriers(expr, aliases, scalar_names);
    for item in &mut select.projection {
        match item {
            SelectItem::Column { name, alias } => {
                if let Some(carrier) = aliases.get(name).filter(|_| {
                    !scalar_names.contains(&ColumnIdentifierPath::reference_field_key(name))
                }) {
                    // The private carrier is an execution key. A whole row
                    // retains the alias the query wrote for its output label.
                    if alias.is_none() {
                        *alias = Some(name.clone());
                    }
                    name.clone_from(carrier);
                } else if let Some(carried) = carried_reference(name, aliases) {
                    *name = carried;
                }
            }
            SelectItem::Expr { expr, .. } => rewrite(expr),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    rewrite(expr);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                {
                    rewrite(expr);
                }
                for order in &mut function.order_by {
                    rewrite(&mut order.expr);
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        rewrite(expr);
    }
    for expr in select
        .group_by
        .iter_mut()
        .chain(&mut select.distinct_on)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
        .filter(|expr| !names_output(expr))
    {
        rewrite(expr);
    }
}

fn scope_names(
    source: &QuerySource,
    aliases: &mut Vec<(String, String)>,
    visible: &mut HashSet<String>,
) -> Result<(), CassieError> {
    let table = match source {
        QuerySource::Aliased { alias, .. } => {
            if let Ok(path) = ColumnIdentifierPath::parse(alias) {
                aliases.push((path.declared_name(), alias.clone()));
            }
            return Ok(());
        }
        QuerySource::TableSample { source, .. } => return scope_names(source, aliases, visible),
        QuerySource::Join { left, right, .. } => {
            scope_names(left, aliases, visible)?;
            return scope_names(right, aliases, visible);
        }
        QuerySource::Collection(name) => name.to_string(),
        QuerySource::Cte(name) => crate::sql::cte_identity::qualifier(name),
        QuerySource::Subquery { alias, .. } if alias == crate::sql::ast::UNNAMED_SUBQUERY_ALIAS => {
            return Ok(());
        }
        QuerySource::TableFunction { name, .. } | QuerySource::Subquery { alias: name, .. } => {
            name.clone()
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => return Ok(()),
    };
    // Distinct schema-qualified tables can share an unaliased local name.
    if !table.is_empty() && !visible.insert(table.clone()) {
        return Err(duplicate_name(&crate::catalog::local_name(&table)));
    }
    Ok(())
}

/// A bare alias in a join condition is the row of the renamed relation.
fn rename_condition_rows(
    source: &mut QuerySource,
    aliases: &HashMap<String, String>,
    scalar_names: &HashSet<String>,
) {
    fn visit(
        expr: &Expr,
        aliases: &HashMap<String, String>,
        scalar_names: &HashSet<String>,
    ) -> Expr {
        if let Expr::Column(name) = expr {
            if !scalar_names.contains(&ColumnIdentifierPath::reference_field_key(name)) {
                if let Some(carrier) = aliases.get(name) {
                    return Expr::Column(carrier.clone());
                }
            }
        }
        expr.map_children(|child| visit(child, aliases, scalar_names))
    }
    match source {
        QuerySource::TableSample { source, .. } => {
            rename_condition_rows(source, aliases, scalar_names);
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            rename_condition_rows(left, aliases, scalar_names);
            rename_condition_rows(right, aliases, scalar_names);
            *on = visit(on, aliases, scalar_names);
        }
        _ => {}
    }
}

fn rename_source(source: &mut QuerySource, allocated: &HashMap<String, String>) {
    match source {
        QuerySource::TableSample { source, .. } => rename_source(source, allocated),
        QuerySource::Aliased { alias, .. } => {
            if let Ok(path) = ColumnIdentifierPath::parse(alias) {
                if let Some(carrier) = allocated.get(&path.declared_name()) {
                    alias.clone_from(carrier);
                }
            }
        }
        QuerySource::Join { left, right, .. } => {
            rename_source(left, allocated);
            rename_source(right, allocated);
        }
        _ => {}
    }
}

fn query_names(select: &SelectStatement, names: &mut HashSet<String>) {
    source_names(&select.source, names);
    for item in &select.projection {
        match item {
            SelectItem::Column { name, .. } => reference_names(name, names),
            SelectItem::Wildcard => {}
            SelectItem::Expr { expr, .. } => expression_names(expr, names),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions() {
                    expression_names(expr, names);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(&function.partition_by)
                {
                    expression_names(expr, names);
                }
                for order in &function.order_by {
                    expression_names(&order.expr, names);
                }
            }
        }
    }
    for expr in select
        .filter
        .iter()
        .chain(&select.having)
        .chain(&select.group_by)
        .chain(&select.distinct_on)
        .chain(&select.limit)
        .chain(&select.offset)
    {
        expression_names(expr, names);
    }
    for order in &select.order {
        expression_names(&order.expr, names);
    }
    for cte in &select.ctes {
        match &cte.query {
            CteQuery::Simple(statement) => statement_names(statement, names),
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                statement_names(base, names);
                statement_names(recursive, names);
            }
        }
    }
    if let Some(set) = &select.set {
        query_names(&set.right, names);
    }
}

fn source_names(source: &QuerySource, names: &mut HashSet<String>) {
    match source {
        QuerySource::Aliased { source, alias, .. } => {
            if let Ok(path) = ColumnIdentifierPath::parse(alias) {
                names.insert(path.declared_name());
            }
            names.insert(cassie_binder::aliases::qualifier(alias));
            source_names(source, names);
        }
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            source_names(source, names);
            expression_names(rate, names);
            if let Some(seed) = repeatable {
                expression_names(seed, names);
            }
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            source_names(left, names);
            source_names(right, names);
            expression_names(on, names);
        }
        QuerySource::Collection(name) => names.extend(crate::catalog::qualifier_variants(name)),
        QuerySource::Cte(name) => names.extend(crate::catalog::qualifier_variants(
            &crate::sql::cte_identity::qualifier(name),
        )),
        QuerySource::Subquery { alias, select, .. } => {
            names.extend(crate::catalog::qualifier_variants(alias));
            query_names(select, names);
        }
        QuerySource::TableFunction { name, function, .. } => {
            names.extend(crate::catalog::qualifier_variants(name));
            for expr in function.expressions() {
                expression_names(expr, names);
            }
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

fn statement_names(statement: &crate::sql::ast::ParsedStatement, names: &mut HashSet<String>) {
    if let QueryStatement::Select(select) = &statement.statement {
        query_names(select, names);
    }
}

fn reference_names(name: &str, names: &mut HashSet<String>) {
    if let Ok(path) = ColumnIdentifierPath::parse(name) {
        if let Some(qualifier) = path.namespace_qualifier() {
            names.insert(qualifier);
        }
    }
}

fn expression_names(expr: &Expr, names: &mut HashSet<String>) {
    if let Expr::Column(name) = expr {
        reference_names(name, names);
    }
    if let Some(statement) = expr.subquery_statement() {
        statement_names(statement, names);
    }
    expr.for_each_child(|child| expression_names(child, names));
}
