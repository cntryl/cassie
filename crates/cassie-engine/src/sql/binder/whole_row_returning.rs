//! In the `RETURNING` of a write, the name of the target stands for its row,
//! as the name of a table does in a `SELECT` (#2225). The row is built from the
//! columns qualified by that name, so that a source with columns of the same
//! names does not make them ambiguous.

use super::super::boolean_contexts::resolve_nested_source;
use super::super::{wildcard, BindingContext, Catalog, Expr, HashMap, QuerySource, SelectItem};
use super::row_constructor;
use crate::sql::ast::{
    CastIdentity, CommonTableExpression, CteQuery, IdentifierPath, QueryStatement,
};
use crate::types::DataType;

/// What a write can be read by in its `RETURNING` list.
struct Written<'a> {
    table: &'a IdentifierPath,
    alias: Option<&'a str>,
    /// The `FROM` or `USING` source, with the `WITH` queries it can read.
    source: Option<(&'a QuerySource, &'a [CommonTableExpression])>,
}

/// The row of the target and the name that stands for it.
struct TargetRow {
    name: String,
    qualifier: String,
    row: Expr,
}

/// Rewrites the writes of `statement`, those in its `WITH` queries included.
pub(super) fn rewrite(statement: &mut QueryStatement, catalog: &Catalog, context: &BindingContext) {
    let (written, returning) = match statement {
        QueryStatement::Explain(explain) => {
            return rewrite(&mut explain.statement.statement, catalog, context);
        }
        QueryStatement::Select(select) => {
            return rewrite_queries(&mut select.ctes, catalog, context);
        }
        QueryStatement::Insert(insert) => {
            rewrite_queries(&mut insert.ctes, catalog, context);
            let written = Written {
                table: &insert.table,
                alias: insert.alias.as_deref(),
                source: None,
            };
            (written, &mut insert.returning)
        }
        QueryStatement::Update(update) => {
            rewrite_queries(&mut update.ctes, catalog, context);
            let queries = update.ctes.as_slice();
            let source = update.from.as_ref();
            let written = Written {
                table: &update.table,
                alias: update.alias.as_deref(),
                source: source.map(|from| (&from.source, queries)),
            };
            (written, &mut update.returning)
        }
        QueryStatement::Delete(delete) => {
            rewrite_queries(&mut delete.ctes, catalog, context);
            let queries = delete.ctes.as_slice();
            let source = delete.using.as_ref();
            let written = Written {
                table: &delete.table,
                alias: delete.alias.as_deref(),
                source: source.map(|using| (&using.source, queries)),
            };
            (written, &mut delete.returning)
        }
        QueryStatement::Merge(merge) => {
            rewrite_queries(&mut merge.ctes, catalog, context);
            let written = Written {
                table: &merge.table,
                alias: merge.alias.as_deref(),
                source: Some((&merge.source.source, merge.ctes.as_slice())),
            };
            (written, &mut merge.returning)
        }
        _ => return,
    };
    if returning.is_empty() {
        return;
    }
    let Some(target) = written.target_row(catalog, context) else {
        return;
    };
    for item in returning.iter_mut() {
        target.rewrite_item(item);
    }
}

fn rewrite_queries(
    queries: &mut [CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
) {
    for query in queries {
        if let CteQuery::Simple(statement) = &mut query.query {
            rewrite(&mut statement.statement, catalog, context);
        }
    }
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
        let is_column = row_type.fields.iter().any(|field| {
            crate::sql::ColumnIdentifierPath::matches_stored_field(&name, &field.name)
        });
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
        let Some((source, queries)) = self.source else {
            return false;
        };
        let mut relations = Vec::new();
        relation_names(source, &mut relations);
        if relations
            .iter()
            .any(|relation| crate::sql::ColumnIdentifierPath::matches_stored_field(name, relation))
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
            crate::sql::ColumnIdentifierPath::matches_stored_field(name, column)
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
        crate::sql::ColumnIdentifierPath::matches_stored_field(written, &self.name)
            || written == self.qualifier
    }

    fn rewrite_expr(&self, expr: &mut Expr) {
        match expr {
            Expr::Column(written) if self.is_named(written) => *expr = self.row.clone(),
            other => {
                let _ = other.try_visit_children_mut::<()>(|child| {
                    self.rewrite_expr(child);
                    Ok(())
                });
            }
        }
    }

    fn rewrite_item(&self, item: &mut SelectItem) {
        match item {
            SelectItem::Column { name, alias } if self.is_named(name) => {
                *item = SelectItem::Expr {
                    expr: self.row.clone(),
                    alias: Some(alias.take().unwrap_or_else(|| name.clone())),
                };
            }
            SelectItem::Expr { expr, .. } => self.rewrite_expr(expr),
            SelectItem::Function { function, .. } => {
                for argument in function.expressions_mut() {
                    self.rewrite_expr(argument);
                }
            }
            SelectItem::Column { .. }
            | SelectItem::WindowFunction { .. }
            | SelectItem::Wildcard => {}
        }
    }
}
