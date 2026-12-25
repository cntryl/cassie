//! PostgreSQL's names for the unaliased function columns of a query whose columns
//! are read by name: by another query, or as the columns of a view or table. The
//! parser keeps a function's name as it is written and reads some syntax as a
//! call of an internal function.

use crate::catalog::Catalog;
use crate::sql::ast::{
    CteQuery, Expr, QuerySource, QueryStatement, SelectItem, SelectStatement,
    ARRAY_CONSTRUCTOR_FUNCTION, NAMED_ROW_FUNCTION, ROW_CONSTRUCTOR_FUNCTION,
};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, Schema};
use cassie_binder::BindingContext;
use cassie_runtime::CassieError;

/// The columns of a view, materialized view or projection that holds `select`,
/// each function column under its `PostgreSQL` name. Rows are matched to them
/// by position, so the query itself keeps the names it was written with.
///
/// # Errors
///
/// Returns an error when the columns of the query cannot be typed.
pub(crate) fn relation_schema(
    select: &SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Schema, CassieError> {
    let mut named = select.clone();
    name_function_columns(&mut named.projection);
    super::inference::infer_select_schema_with_context(&named, catalog, context)
}

/// The type of a new column that stores a query's result of the type `data_type`
/// with the modifier `typmod`. A column of `char` or `bit` holds one character or
/// bit when it has no length, so a result of any length needs `text` or
/// `bit varying`.
pub(crate) fn stored_type(data_type: DataType, typmod: i32) -> DataType {
    if typmod >= 0 {
        return data_type;
    }
    match data_type {
        DataType::Array(element) => DataType::Array(Box::new(stored_type(*element, typmod))),
        DataType::Char { .. } => DataType::Text,
        DataType::Extended(ExtendedType::Bit { .. }) => {
            DataType::Extended(ExtendedType::VarBit { length: None })
        }
        other => other,
    }
}

/// Names the columns of the query that fills a new table.
pub(crate) fn name_table_columns(statement: &mut QueryStatement) {
    if let QueryStatement::Select(select) = statement {
        name_function_columns(&mut select.projection);
    }
}

/// Names the function columns of the derived tables in `source`. The source of
/// a joined write is read by name before it is bound.
pub(super) fn name_source_columns(source: &mut QuerySource) {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            name_source_columns(source);
        }
        QuerySource::Join { left, right, .. } => {
            name_source_columns(left);
            name_source_columns(right);
        }
        QuerySource::Subquery { select, .. } => name_nested_columns(select),
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::SingleRow
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. } => {}
    }
}

/// [`name_source_columns`] for a derived table and what a `*` in it passes on.
fn name_nested_columns(select: &mut SelectStatement) {
    name_function_columns(&mut select.projection);
    name_source_columns(&mut select.source);
    for cte in &mut select.ctes {
        let body = match &mut cte.query {
            CteQuery::Simple(statement) => statement,
            CteQuery::Recursive { base, .. } => base,
        };
        if let QueryStatement::Select(body) = &mut body.statement {
            name_nested_columns(body);
        }
    }
}

/// Gives each such column of `items` its name as an alias.
pub(super) fn name_function_columns(items: &mut [SelectItem]) {
    for item in items {
        let (name, alias) = match item {
            SelectItem::Function { function, alias } => (function.name.as_str(), alias),
            SelectItem::WindowFunction { function, alias } => (function.name.as_str(), alias),
            SelectItem::Expr { expr, alias } => match naming_function(expr) {
                Some(name) => (name, alias),
                None => continue,
            },
            SelectItem::Column { .. } | SelectItem::Wildcard => continue,
        };
        if alias.is_none() {
            *alias = column_name(name).filter(|label| label != name);
        }
    }
}

/// The same for the columns that a `WITH` query exposes: those of its select
/// list, or of the `RETURNING` list of a write.
pub(super) fn name_with_query_columns(query: &mut CteQuery) {
    let statement = match query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    match &mut statement.statement {
        QueryStatement::Select(select) => name_function_columns(&mut select.projection),
        QueryStatement::Insert(insert) => name_function_columns(&mut insert.returning),
        QueryStatement::Update(update) => name_function_columns(&mut update.returning),
        QueryStatement::Delete(delete) => name_function_columns(&mut delete.returning),
        QueryStatement::Merge(merge) => name_function_columns(&mut merge.returning),
        _ => {}
    }
}

/// The function whose name an expression without an alias takes.
fn naming_function(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Function(function) => Some(&function.name),
        Expr::Cast { expr, .. } => match expr.as_ref() {
            Expr::Function(function) => Some(&function.name),
            _ => None,
        },
        Expr::Collate { expr, .. } | Expr::ArraySubscript { array: expr, .. } => {
            naming_function(expr)
        }
        _ => None,
    }
}

/// The name PostgreSQL gives a column that holds a call of `function`, or `None`
/// for internal syntax whose column is not named after a function.
fn column_name(function: &str) -> Option<String> {
    if function == ARRAY_CONSTRUCTOR_FUNCTION {
        return Some("array".to_owned());
    }
    if function == ROW_CONSTRUCTOR_FUNCTION || function == NAMED_ROW_FUNCTION {
        return Some("row".to_owned());
    }
    if function.starts_with("__cassie_") || function.contains('"') {
        return None;
    }
    let local = function.rsplit('.').next().unwrap_or(function);
    Some(if local.eq_ignore_ascii_case("trim") {
        "btrim".to_owned()
    } else {
        local.to_ascii_lowercase()
    })
}
