use std::collections::BTreeSet;

use super::BindingContext;
use crate::catalog::{
    parse_name, relation_database_name, Catalog, FunctionMeta, ParsedName, ViewMeta,
};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, ParsedStatement, QuerySource, QueryStatement,
    SelectItem, SelectStatement,
};

/// The stored context used for relation and function names in a view body.
pub(crate) fn stored_view_binding_context(
    catalog: &Catalog,
    default_database: &str,
    view: &ViewMeta,
    relations: &[String],
) -> Option<BindingContext> {
    if view.function_dependency_database.is_empty()
        && view.function_dependency_search_path.is_empty()
    {
        return None;
    }
    let database = if view.function_dependency_database.is_empty() {
        default_database.to_owned()
    } else {
        view.function_dependency_database.clone()
    };
    let search_path = view.function_dependency_search_path.clone();
    let unscoped = catalog.list_namespaces().is_empty()
        || relations
            .iter()
            .any(|name| catalog.get_collection(name).is_some())
        || has_unscoped_routines_or_graphs(catalog, view, &database);
    let context = if unscoped {
        BindingContext::unscoped(database, search_path)
    } else {
        BindingContext::scoped(database, search_path)
    };
    Some(context.with_definition_relations(&view.definition_relations))
}

fn has_unscoped_routines_or_graphs(catalog: &Catalog, view: &ViewMeta, database: &str) -> bool {
    catalog.list_functions().iter().any(|function| {
        retained_view_function(view, function, database)
            || matches!(
                parse_name(&function.name),
                Ok(ParsedName::SchemaQualified { schema, .. })
                    if view.function_dependency_search_path.iter().any(|entry| {
                        entry.eq_ignore_ascii_case(&schema)
                    })
            )
    }) || catalog.list_property_graphs().iter().any(|graph| {
        matches!(
            parse_name(&graph.name),
            Ok(ParsedName::SchemaQualified { .. } | ParsedName::Unqualified(_))
        )
    })
}

pub(crate) fn retained_view_function(
    view: &ViewMeta,
    function: &FunctionMeta,
    database: &str,
) -> bool {
    view.function_dependency_ids.contains(&function.object_id)
        && relation_database_name(&function.name)
            .is_none_or(|owner| owner.eq_ignore_ascii_case(database))
}

/// What a select reads: relations by name and `GRAPH_TABLE` graphs by name.
#[derive(Default)]
struct Collected {
    relations: BTreeSet<String>,
    graphs: BTreeSet<String>,
    ctes: BTreeSet<String>,
}

pub(crate) fn select_referenced_relations(statement: &SelectStatement) -> Vec<String> {
    let mut collected = Collected::default();
    collect_select(statement, &mut collected);
    collected.relations.into_iter().collect()
}

/// The graph names, as written, that `GRAPH_TABLE` sources of the select read.
pub(crate) fn select_referenced_graphs(statement: &SelectStatement) -> Vec<String> {
    let mut collected = Collected::default();
    collect_select(statement, &mut collected);
    collected.graphs.into_iter().collect()
}

fn collect_select(statement: &SelectStatement, relations: &mut Collected) {
    let inherited = relations.ctes.clone();
    for cte in &statement.ctes {
        // A nonrecursive body sees prior definitions, not its own new name.
        collect_cte(cte, relations);
        relations.ctes.insert(cte.name.clone());
    }
    collect_source(&statement.source, relations);
    for item in &statement.projection {
        collect_item(item, relations);
    }
    for expression in statement
        .filter
        .iter()
        .chain(&statement.distinct_on)
        .chain(&statement.group_by)
        .chain(statement.having.iter())
        .chain(statement.limit.iter())
        .chain(statement.offset.iter())
    {
        collect_expression(expression, relations);
    }
    for order in &statement.order {
        collect_expression(&order.expr, relations);
    }
    if let Some(set) = &statement.set {
        collect_select(&set.right, relations);
    }
    relations.ctes = inherited;
}

fn collect_cte(cte: &CommonTableExpression, relations: &mut Collected) {
    match &cte.query {
        CteQuery::Simple(statement) => collect_parsed_statement(statement, relations),
        CteQuery::Recursive {
            base, recursive, ..
        } => {
            collect_parsed_statement(base, relations);
            let inherited = relations.ctes.clone();
            relations.ctes.insert(cte.name.clone());
            collect_parsed_statement(recursive, relations);
            relations.ctes = inherited;
        }
    }
    if let Some(cycle) = &cte.cycle {
        collect_expression(&cycle.mark_value, relations);
        collect_expression(&cycle.default_value, relations);
    }
}

fn collect_parsed_statement(statement: &ParsedStatement, relations: &mut Collected) {
    if let QueryStatement::Select(select) = &statement.statement {
        collect_select(select, relations);
    }
}

fn collect_source(source: &QuerySource, relations: &mut Collected) {
    match source {
        QuerySource::Collection(name) => {
            if !crate::sql::cte_identity::reference_name(name)
                .is_some_and(|local| relations.ctes.contains(local))
            {
                relations.relations.insert(name.to_string());
            }
        }
        QuerySource::Values { rows } => {
            for expression in rows.iter().flatten() {
                collect_expression(expression, relations);
            }
        }
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            collect_source(source, relations);
            collect_expression(rate, relations);
            if let Some(repeatable) = repeatable {
                collect_expression(repeatable, relations);
            }
        }
        QuerySource::Aliased { source, .. } => collect_source(source, relations),
        QuerySource::TableFunction { function, form, .. } => {
            for expression in function.expressions() {
                collect_expression(expression, relations);
            }
            if let Some(table) = form.as_deref().and_then(|form| form.graph_table()) {
                // A view over a graph depends on the graph, which depends on its mapped tables.
                relations.graphs.insert(table.graph.to_string());
                for expression in table.expressions() {
                    collect_expression(expression, relations);
                }
            }
        }
        QuerySource::Subquery { select, .. } => collect_select(select, relations),
        QuerySource::Join {
            left, right, on, ..
        } => {
            collect_source(left, relations);
            collect_source(right, relations);
            collect_expression(on, relations);
        }
        QuerySource::Cte(_) | QuerySource::SingleRow => {}
    }
}

fn collect_item(item: &SelectItem, relations: &mut Collected) {
    match item {
        SelectItem::Expr { expr, .. } => collect_expression(expr, relations),
        SelectItem::Function { function, .. } => {
            for expression in function.expressions() {
                collect_expression(expression, relations);
            }
        }
        SelectItem::WindowFunction { function, .. } => {
            for expression in function
                .args
                .iter()
                .chain(function.filter.as_deref())
                .chain(&function.partition_by)
                .chain(function.order_by.iter().map(|order| &order.expr))
            {
                collect_expression(expression, relations);
            }
            for order in &function.order_by {
                collect_expression(&order.expr, relations);
            }
        }
        SelectItem::Wildcard | SelectItem::Column { .. } => {}
    }
}

fn collect_expression(expression: &Expr, relations: &mut Collected) {
    expression.any_descendant_or_self(&mut |candidate| {
        match candidate {
            Expr::Exists(statement) => collect_parsed_statement(statement, relations),
            Expr::Subquery(subquery) => {
                collect_parsed_statement(&subquery.query, relations);
            }
            _ => {}
        }
        false
    });
}
