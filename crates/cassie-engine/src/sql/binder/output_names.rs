//! PostgreSQL's names for the unaliased function columns of a query that another
//! query reads. The parser keeps a function's name as it is written and reads
//! some syntax as a call of an internal function.

use crate::sql::ast::{
    CteQuery, Expr, QueryStatement, SelectItem, ARRAY_CONSTRUCTOR_FUNCTION, NAMED_ROW_FUNCTION,
    ROW_CONSTRUCTOR_FUNCTION,
};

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
