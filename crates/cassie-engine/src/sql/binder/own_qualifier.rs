//! Removes a single-relation query's own qualifier from its column references.
//!
//! `SELECT t.name FROM t WHERE t.k = 1` names the same columns as the bare
//! spelling. Rows read from a lone relation carry bare column names, so every
//! read path (projected, indexed, top-k, aggregate and full scan) resolves the
//! bare form. Joins keep their qualifiers because their rows carry qualified
//! aliases, and lateral subqueries keep theirs because their rows are combined
//! with the outer row, where a bare name could match an outer column instead.

use crate::sql::ast::{
    DeleteStatement, Expr, OrderExpr, QuerySource, SelectItem, SelectStatement, UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;

/// Rewrites `select`'s own-qualified column references to bare names when its
/// source is a single collection or CTE.
pub(super) fn strip_select_own_qualifiers(
    select: &mut SelectStatement,
    catalog: &super::Catalog,
    context: &super::BindingContext,
) {
    let qualifiers = match &select.source {
        QuerySource::Collection(name) => collection_qualifiers(name, catalog, context),
        QuerySource::Cte(name) => {
            crate::catalog::qualifier_variants(&crate::sql::cte_identity::qualifier(name))
        }
        _ => return,
    };
    for item in &mut select.projection {
        strip_select_item(item, &qualifiers);
    }
    strip_optional(&mut select.filter, &qualifiers);
    strip_all(&mut select.group_by, &qualifiers);
    strip_optional(&mut select.having, &qualifiers);
    strip_optional(&mut select.limit, &qualifiers);
    strip_optional(&mut select.offset, &qualifiers);
    let order = select.order.iter_mut().map(|item| &mut item.expr);
    for expr in order.chain(&mut select.distinct_on) {
        strip_result_name(expr, &select.projection, &qualifiers);
    }
}

/// Strips the qualifier of a name in `ORDER BY` or `DISTINCT ON`, where a bare
/// name is an output's first. So the qualifier stays where an output of the bare
/// name is another one than this column.
fn strip_result_name(expr: &mut Expr, projection: &[SelectItem], qualifiers: &[String]) {
    let stripped = strip_expr(expr, qualifiers);
    if !matches!(&stripped, Expr::Column(name) if output_takes(name, projection)) {
        *expr = stripped;
    } else if let Expr::Column(name) = expr {
        // Rows know the relation by its folded name.
        if let Ok(path) = ColumnIdentifierPath::parse(name) {
            *name = path.lookup_key();
        }
    }
}

/// Whether an alias of `projection` gives the name `name` to another value than
/// that of the column.
pub(super) fn output_takes(name: &str, projection: &[SelectItem]) -> bool {
    let key = ColumnIdentifierPath::reference_field_key(name);
    projection.iter().any(|item| {
        let alias = match item {
            SelectItem::Wildcard => None,
            SelectItem::Column { alias, .. }
            | SelectItem::Function { alias, .. }
            | SelectItem::Expr { alias, .. }
            | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
        };
        alias.is_some_and(|alias| ColumnIdentifierPath::stored_field_key(alias) == key)
            && !matches!(item, SelectItem::Column { name, .. }
                if ColumnIdentifierPath::reference_field_key(name) == key)
    })
}

pub(super) fn collection_qualifiers(
    name: &crate::sql::ast::IdentifierPath,
    catalog: &super::Catalog,
    context: &super::BindingContext,
) -> Vec<String> {
    let mut qualifiers = crate::catalog::qualifier_variants(name);
    let Ok(parsed) = name.parsed_name() else {
        return qualifiers;
    };
    if let crate::catalog::ParsedName::SchemaQualified { schema, name }
    | crate::catalog::ParsedName::DatabaseQualified { schema, name, .. } = &parsed
    {
        if crate::catalog::is_temporary_schema(schema) {
            let name = crate::catalog::canonical_identifier_component(name);
            qualifiers.push(format!("pg_temp.{name}"));
        }
    }
    let (schema_names, unqualified_source) = match parsed {
        crate::catalog::ParsedName::Unqualified(local_name) => (
            context
                .relation_search_order()
                .into_iter()
                .map(|schema| (schema.to_string(), local_name.clone()))
                .collect::<Vec<_>>(),
            true,
        ),
        crate::catalog::ParsedName::SchemaQualified { schema, name } => {
            (vec![(schema, name)], false)
        }
        crate::catalog::ParsedName::DatabaseQualified { .. } => return qualifiers,
    };

    for (schema, local_name) in schema_names {
        let schema_qualified = format!(
            "{}.{}",
            crate::catalog::canonical_identifier_component(&schema),
            crate::catalog::canonical_identifier_component(&local_name)
        );
        let candidate = if crate::catalog::is_system_schema(&schema) {
            schema_qualified.clone()
        } else {
            crate::catalog::canonical_relation_name(&context.database, &schema, &local_name)
        };
        // Legacy in-memory catalogs can retain unqualified DDL under a short
        // key. Treat that key as its search-path spelling only when no
        // explicitly qualified relation occupies the logical path.
        let resolves_to_source = super::resolve_relation_name(&candidate, catalog, context)
            .is_ok_and(|resolved| resolved == name.as_str())
            || (unqualified_source
                && !context.scopes_database_objects()
                && !crate::catalog::is_system_schema(&schema)
                && catalog
                    .matching_relation_names(&schema_qualified)
                    .is_empty()
                && super::resolve_relation_name(&local_name, catalog, context)
                    .is_ok_and(|resolved| resolved == name.as_str()));
        if resolves_to_source {
            for qualifier in crate::catalog::qualifier_variants(&candidate) {
                if !qualifiers.contains(&qualifier) {
                    qualifiers.push(qualifier);
                }
            }
        }
    }
    qualifiers
}

/// Rewrites an `UPDATE`'s own-qualified references in its `WHERE` and
/// `RETURNING` clauses and assignment values.
pub(super) fn strip_update_own_qualifiers(statement: &mut UpdateStatement) {
    let qualifiers = crate::catalog::qualifier_variants(&statement.table);
    strip_update_qualifiers(statement, &qualifiers);
}

/// Rewrites `UPDATE` references qualified by any of `qualifiers`, such as the
/// target's alias, to bare names.
pub(super) fn strip_update_qualifiers(statement: &mut UpdateStatement, qualifiers: &[String]) {
    let qualifiers = qualifiers
        .iter()
        .map(|qualifier| qualifier.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let qualifiers = qualifiers.as_slice();
    for (_, value) in &mut statement.assignments {
        *value = strip_expr(value, qualifiers);
    }
    for target in &mut statement.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                crate::sql::ast::ArraySubscript::Index(index) => {
                    *index = strip_expr(index, qualifiers);
                }
                crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                    if let Some(lower) = lower {
                        *lower = strip_expr(lower, qualifiers);
                    }
                    if let Some(upper) = upper {
                        *upper = strip_expr(upper, qualifiers);
                    }
                }
            }
        }
    }
    strip_optional(&mut statement.filter, qualifiers);
    for item in &mut statement.returning {
        strip_select_item(item, qualifiers);
    }
}

/// Rewrites a `DELETE`'s own-qualified references in its `WHERE` and
/// `RETURNING` clauses.
pub(super) fn strip_delete_own_qualifiers(statement: &mut DeleteStatement) {
    let qualifiers = crate::catalog::qualifier_variants(&statement.table);
    strip_delete_qualifiers(statement, &qualifiers);
}

/// Rewrites `DELETE` references qualified by any of `qualifiers` to bare names.
pub(super) fn strip_delete_qualifiers(statement: &mut DeleteStatement, qualifiers: &[String]) {
    let qualifiers = qualifiers
        .iter()
        .map(|qualifier| qualifier.to_ascii_lowercase())
        .collect::<Vec<_>>();
    strip_optional(&mut statement.filter, &qualifiers);
    for item in &mut statement.returning {
        strip_select_item(item, &qualifiers);
    }
}

/// Rewrites `INSERT ... AS alias` references in `ON CONFLICT` and `RETURNING`
/// to bare names; `EXCLUDED` references keep their qualifier.
pub(super) fn strip_insert_qualifiers(
    statement: &mut crate::sql::ast::InsertStatement,
    qualifiers: &[String],
) {
    let qualifiers = qualifiers
        .iter()
        .map(|qualifier| qualifier.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if let Some(on_conflict) = statement.on_conflict.as_mut() {
        if let crate::sql::ast::InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut on_conflict.action
        {
            for (_, value) in assignments {
                *value = strip_expr(value, &qualifiers);
            }
            strip_optional(filter, &qualifiers);
        }
        strip_optional(&mut on_conflict.target_predicate, &qualifiers);
    }
    for item in &mut statement.returning {
        strip_select_item(item, &qualifiers);
    }
}

fn strip_select_item(item: &mut SelectItem, qualifiers: &[String]) {
    match item {
        SelectItem::Column { name, .. } => strip_name(name, qualifiers),
        SelectItem::Function { function, .. } => {
            for expr in function.expressions_mut() {
                *expr = strip_expr(expr, qualifiers);
            }
        }
        SelectItem::Expr { expr, .. } => *expr = strip_expr(expr, qualifiers),
        SelectItem::WindowFunction { function, .. } => {
            strip_all(&mut function.args, qualifiers);
            if let Some(filter) = &mut function.filter {
                **filter = strip_expr(filter, qualifiers);
            }
            strip_all(&mut function.partition_by, qualifiers);
            strip_order(&mut function.order_by, qualifiers);
        }
        SelectItem::Wildcard => {}
    }
}

fn strip_optional(expr: &mut Option<Expr>, qualifiers: &[String]) {
    if let Some(expr) = expr {
        *expr = strip_expr(expr, qualifiers);
    }
}

fn strip_all(exprs: &mut [Expr], qualifiers: &[String]) {
    for expr in exprs {
        *expr = strip_expr(expr, qualifiers);
    }
}

fn strip_order(order: &mut [OrderExpr], qualifiers: &[String]) {
    for item in order {
        item.expr = strip_expr(&item.expr, qualifiers);
    }
}

fn strip_expr(expr: &Expr, qualifiers: &[String]) -> Expr {
    match expr {
        Expr::Column(name) => {
            let mut name = name.clone();
            strip_name(&mut name, qualifiers);
            Expr::Column(name)
        }
        _ => expr.map_children(|child| strip_expr(child, qualifiers)),
    }
}

fn strip_name(name: &mut String, qualifiers: &[String]) {
    let Ok(column) = crate::sql::ColumnIdentifierPath::parse(name) else {
        return;
    };
    if !column.is_qualified() {
        return;
    }
    let field = column.field_lookup_key();
    let lookup_path = column.lookup_key();
    let Some(qualifier) = lookup_path.strip_suffix(&format!(".{field}")) else {
        return;
    };
    if !qualifiers.iter().any(|candidate| candidate == qualifier) {
        return;
    }
    *name = field;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qualifiers() -> Vec<String> {
        crate::catalog::qualifier_variants("postgres.public.tq")
    }

    #[test]
    fn should_strip_every_own_qualifier_variant() {
        // Arrange
        let spellings = ["tq.k", "TQ.k", "public.tq.k", "postgres.public.tq.k"];

        // Act
        let stripped = spellings
            .iter()
            .map(|spelling| {
                let mut name = (*spelling).to_string();
                strip_name(&mut name, &qualifiers());
                name
            })
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(stripped, vec!["k", "k", "k", "k"]);
    }

    #[test]
    fn should_keep_references_qualified_by_another_relation() {
        // Arrange
        let mut name = "other.k".to_string();

        // Act
        strip_name(&mut name, &qualifiers());

        // Assert
        assert_eq!(name, "other.k");
    }

    #[test]
    fn should_strip_aggregate_clause_qualifiers_given_a_single_relation_when_references_are_lowered(
    ) {
        // Arrange
        let parsed = crate::sql::parse_statement(
            "SELECT SUM(DISTINCT tq.k ORDER BY tq.k DESC) FILTER (WHERE tq.flag) FROM tq",
        )
        .expect("aggregate clause syntax");
        let crate::sql::ast::QueryStatement::Select(mut select) = parsed.statement else {
            panic!("SELECT statement");
        };

        // Act
        strip_select_own_qualifiers(
            &mut select,
            &crate::catalog::Catalog::new(),
            &super::super::BindingContext::default(),
        );

        // Assert
        let SelectItem::Function { function, .. } = &select.projection[0] else {
            panic!("aggregate projection");
        };
        let columns = function
            .expressions()
            .map(|expr| match expr {
                Expr::Column(name) => name.as_str(),
                _ => panic!("column expression"),
            })
            .collect::<Vec<_>>();
        assert_eq!(columns, ["k", "flag", "k"]);
    }
}
