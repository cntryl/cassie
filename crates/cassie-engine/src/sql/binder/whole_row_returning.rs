//! In the `RETURNING` of a write, the name of the target or of a source stands
//! for its row, as the name of a table does in a `SELECT` (#2225, #2272). The
//! row is built from the columns qualified by that name, so that a relation with
//! columns of the same names does not make them ambiguous.

use super::super::boolean_contexts::resolve_nested_source;
use super::super::commands::SourceRows;
use super::super::{wildcard, BindingContext, Catalog, Expr, HashMap, QuerySource, SelectItem};
use super::row_constructor;
use crate::sql::ast::{
    CastIdentity, CommonTableExpression, CteQuery, IdentifierPath, MergeMatch, QueryStatement,
};
use crate::types::DataType;
use cassie_runtime::CassieError;

/// What a write can be read by in its `RETURNING` list.
struct Written<'a> {
    table: &'a IdentifierPath,
    alias: Option<&'a str>,
    /// The `FROM` or `USING` source.
    source: Option<SourceRows<'a>>,
}

/// The row of the target and the name that stands for it.
struct TargetRow {
    name: String,
    qualifier: String,
    row: Expr,
}

/// Rewrites the writes of `statement`, those in its `WITH` queries included.
pub(super) fn rewrite(
    statement: &mut QueryStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let (written, returning, filter) = match statement {
        QueryStatement::Explain(explain) => {
            return rewrite(&mut explain.statement.statement, catalog, context);
        }
        QueryStatement::Select(select) => {
            return rewrite_queries(&mut select.ctes, catalog, context);
        }
        QueryStatement::Insert(insert) => {
            rewrite_queries(&mut insert.ctes, catalog, context)?;
            let written = Written {
                table: &insert.table,
                alias: insert.alias.as_deref(),
                source: None,
            };
            (written, &mut insert.returning, None)
        }
        QueryStatement::Update(update) => {
            rewrite_queries(&mut update.ctes, catalog, context)?;
            let source = update.from.as_ref().map(|from| SourceRows {
                source: &from.source,
                queries: &update.ctes,
                may_lack: false,
            });
            let written = Written {
                table: &update.table,
                alias: update.alias.as_deref(),
                source,
            };
            (written, &mut update.returning, update.filter.as_mut())
        }
        QueryStatement::Delete(delete) => {
            rewrite_queries(&mut delete.ctes, catalog, context)?;
            let source = delete.using.as_ref().map(|using| SourceRows {
                source: &using.source,
                queries: &delete.ctes,
                may_lack: false,
            });
            let written = Written {
                table: &delete.table,
                alias: delete.alias.as_deref(),
                source,
            };
            (written, &mut delete.returning, delete.filter.as_mut())
        }
        QueryStatement::Merge(merge) => {
            rewrite_queries(&mut merge.ctes, catalog, context)?;
            let source = SourceRows {
                source: &merge.source.source,
                queries: &merge.ctes,
                may_lack: merge
                    .clauses
                    .iter()
                    .any(|clause| clause.kind == MergeMatch::NotMatchedBySource),
            };
            let written = Written {
                table: &merge.table,
                alias: merge.alias.as_deref(),
                source: Some(source),
            };
            (written, &mut merge.returning, None)
        }
        _ => return Ok(()),
    };
    let filter = filter.filter(|expr| {
        let name = written.alias.map_or_else(
            || crate::catalog::local_name(written.table.as_ref()),
            str::to_owned,
        );
        expr.any_descendant_or_self(
            &mut |node| matches!(node, Expr::Column(column) if column == &name),
        )
    });
    if returning.is_empty() && filter.is_none() {
        return Ok(());
    }
    let target = written.target_row(catalog, context);
    if let (Some(filter), Some(target)) = (filter, &target) {
        rewrite_expr(filter, &|name| {
            Ok(target.is_named(name).then(|| target.row.clone()))
        })?;
    }
    if let Some(target) = &target {
        expand_target_stars(returning, target);
    }
    let row = |name: &str| match (&target, &written.source) {
        (Some(target), _) if target.is_named(name) => Ok(Some(target.row.clone())),
        (_, Some(source)) => source.row(name, written.table, (catalog, context)),
        _ => Ok(None),
    };
    returning
        .iter_mut()
        .try_for_each(|item| rewrite_item(item, &row))
}

fn expand_target_stars(returning: &mut [SelectItem], target: &TargetRow) {
    for item in returning {
        let call = match &*item {
            SelectItem::Function { function, .. } => function,
            SelectItem::Expr {
                expr: Expr::Function(call),
                ..
            } => call.as_ref(),
            _ => continue,
        };
        if call.name != crate::sql::ast::FIELD_ACCESS_FUNCTION {
            continue;
        }
        if let [Expr::Column(name), Expr::StringLiteral(field)] = call.args.as_slice() {
            if field == crate::sql::ast::FIELD_ACCESS_ALL && target.is_named(name) {
                *item = SelectItem::Column {
                    name: format!("{}.*", target.qualifier),
                    alias: None,
                };
            }
        }
    }
}

fn rewrite_queries(
    queries: &mut [CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for query in queries {
        if let CteQuery::Simple(statement) = &mut query.query {
            rewrite(&mut statement.statement, catalog, context)?;
        }
    }
    Ok(())
}

impl Written<'_> {
    /// `None` when the name of the target means something else: a column, or a
    /// relation of the source.
    fn target_row(&self, catalog: &Catalog, context: &BindingContext) -> Option<TargetRow> {
        let canonical =
            super::super::resolve_relation_name(self.table.as_str(), catalog, context).ok()?;
        let row_type =
            cassie_catalog::user_types::relation_row_type_unconstrained(catalog, &canonical)?;
        let name = self
            .alias
            .map_or_else(|| crate::catalog::local_name(&canonical), str::to_owned);
        let is_column = row_type
            .fields
            .iter()
            .any(|field| field.name.eq_ignore_ascii_case(&name));
        if is_column || self.source_uses(&name, catalog, context) {
            return None;
        }
        let qualifier = crate::catalog::canonical_identifier_component(&name);
        let columns = row_type
            .fields
            .iter()
            .map(|field| {
                let column = crate::catalog::canonical_identifier_component(&field.name);
                Expr::Column(format!("{qualifier}.{column}"))
            })
            .collect();
        let row = Expr::Cast {
            expr: Box::new(row_constructor(columns)),
            data_type: DataType::Composite(row_type),
            source_type: None,
            identity: CastIdentity::Scalar,
        };
        Some(TargetRow {
            name,
            qualifier,
            row,
        })
    }

    /// Whether the source has a relation or a column called `name`, or columns
    /// that cannot be told.
    fn source_uses(&self, name: &str, catalog: &Catalog, context: &BindingContext) -> bool {
        let Some(SourceRows {
            source, queries, ..
        }) = self.source
        else {
            return false;
        };
        let mut relations = Vec::new();
        relation_names(source, &mut relations);
        if relations
            .iter()
            .any(|relation| relation.trim_matches('"').eq_ignore_ascii_case(name))
        {
            return true;
        }
        let names = queries.iter().map(|query| query.name.clone()).collect();
        let mut found = source.clone();
        if resolve_nested_source(&mut found, &names, catalog, context).is_err() {
            return true;
        }
        let columns = wildcard::wildcard_output_fields(&found, queries, catalog, &HashMap::new());
        let Ok(columns) = columns else {
            return true;
        };
        columns.iter().any(|field| {
            let column = field.name.rsplit('.').next().unwrap_or(&field.name);
            column.trim_matches('"').eq_ignore_ascii_case(name)
        })
    }
}

/// The names the relations of a source are read by.
fn relation_names(source: &QuerySource, names: &mut Vec<String>) {
    match source {
        QuerySource::Collection(path) => names.push(crate::catalog::local_name(path.as_str())),
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            names.push(name.clone());
        }
        QuerySource::Subquery { alias, .. } | QuerySource::Aliased { alias, .. } => {
            names.push(alias.clone());
        }
        QuerySource::TableSample { source, .. } => relation_names(source, names),
        QuerySource::Join { left, right, .. } => {
            relation_names(left, names);
            relation_names(right, names);
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

impl TargetRow {
    fn is_named(&self, written: &str) -> bool {
        written.eq_ignore_ascii_case(&self.name) || written == self.qualifier
    }
}

/// The row that a name stands for, if it does.
type RowOf<'a> = dyn Fn(&str) -> Result<Option<Expr>, CassieError> + 'a;

fn rewrite_expr(expr: &mut Expr, row: &RowOf<'_>) -> Result<(), CassieError> {
    if let Expr::Column(name) = &*expr {
        if let Some(found) = row(name)? {
            *expr = found;
        }
        return Ok(());
    }
    expr.try_visit_children_mut(|child| rewrite_expr(child, row))
}

fn rewrite_item(item: &mut SelectItem, row: &RowOf<'_>) -> Result<(), CassieError> {
    match item {
        SelectItem::Column { name, alias } => {
            if let Some(expr) = row(name)? {
                *item = SelectItem::Expr {
                    expr,
                    alias: Some(alias.take().unwrap_or_else(|| name.clone())),
                };
            }
            Ok(())
        }
        SelectItem::Expr { expr, .. } => rewrite_expr(expr, row),
        SelectItem::Function { function, .. } => function
            .expressions_mut()
            .try_for_each(|argument| rewrite_expr(argument, row)),
        SelectItem::WindowFunction { .. } | SelectItem::Wildcard => Ok(()),
    }
}
