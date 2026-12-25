//! Freeze literal input at definition time for SQL that is stored and reparsed.
//! Keep parameters, clock functions, comments and untyped strings as written.

use super::coalesce_results::ResultTypes;
use super::{BindingContext, Catalog, DataType, Expr, QueryStatement};
use crate::sql::ast::{InsertSource, InsertStatement};
use crate::types::stored_text::{
    follows_session, stored_text_in_every_session, try_stored_text_in,
};
use cassie_ddl::sql_text_tokens::{tokenize, Kind, Token};
use cassie_runtime::CassieError;

pub(crate) fn definition_sql(
    sql: &str,
    statement: &QueryStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let Some(session) = context.temporal.as_deref() else {
        return Ok(sql.to_owned());
    };
    let mut replacements = Vec::new();
    let mut record = |token: Token, text: &str, kind: &DataType| -> Result<(), CassieError> {
        if follows_session(kind) && stored_text_in_every_session(text, kind).is_none() {
            if let Some(value) = try_stored_text_in(text, kind, session) {
                let value = value.map_err(CassieError::TypeInput)?;
                replacements.push((
                    token.start,
                    token.end,
                    format!("'{}'", value.replace('\'', "''")),
                ));
            }
        }
        Ok(())
    };
    match statement {
        QueryStatement::Select(select) => {
            if let Some(filter) = &select.filter {
                let types =
                    ResultTypes::for_source(&select.source, &select.ctes, catalog, context)?;
                let tokens = tokenize(sql);
                for (token, text, kind) in comparisons(sql, &tokens, filter, &types) {
                    record(token, &text, &kind)?;
                }
            }
        }
        QueryStatement::Insert(insert) => {
            for (token, text, kind) in assignments(sql, insert, catalog, context)? {
                record(token, text, &kind)?;
            }
        }
        _ => {}
    }
    replacements.sort_unstable_by_key(|(start, _, _)| *start);
    replacements.dedup_by_key(|(start, _, _)| *start);
    let mut output = sql.to_owned();
    for (start, end, value) in replacements.into_iter().rev() {
        output.replace_range(start..end, &value);
    }
    Ok(output)
}

/// A literal in a direct predicate is identified by both its spelling and
/// its column. This permits a projection to contain the same string as text.
fn comparisons(
    sql: &str,
    tokens: &[Token],
    filter: &Expr,
    types: &ResultTypes,
) -> Vec<(Token, String, DataType)> {
    let mut found = Vec::new();
    filter.any_descendant_or_self(&mut |expr| {
        let Expr::Binary { left, op, right } = expr else {
            return false;
        };
        if !super::typed_constants::is_comparison(op) {
            return false;
        }
        let (column, text, reversed) = match (left.as_ref(), right.as_ref()) {
            (column @ Expr::Column(_), Expr::StringLiteral(text)) => (column, text, false),
            (Expr::StringLiteral(text), column @ Expr::Column(_)) => (column, text, true),
            _ => return false,
        };
        let Some(kind) = types.expression_type(column).filter(follows_session) else {
            return false;
        };
        let Expr::Column(name) = column else {
            return false;
        };
        let Ok(column) = crate::sql::ColumnIdentifierPath::parse(name) else {
            return false;
        };
        for (index, token) in tokens.iter().enumerate() {
            if !literal_matches(sql, token, text) {
                continue;
            }
            let adjacent = if reversed {
                adjacent_column(sql, tokens[index + 1..].iter())
            } else {
                adjacent_column(sql, tokens[..index].iter().rev())
            };
            if adjacent.is_some_and(|name| column.matches_field_name(&name)) {
                found.push((*token, text.clone(), kind.clone()));
            }
        }
        false
    });
    found
}

fn adjacent_column<'a>(sql: &str, mut tokens: impl Iterator<Item = &'a Token>) -> Option<String> {
    let op = tokens.next()?;
    if !matches!(op.text(sql), "=" | "<" | ">" | "!") {
        return None;
    }
    tokens
        .find(|token| !matches!(token.text(sql), "=" | "<" | ">" | "!"))?
        .identifier(sql)
}

/// Match the VALUES list in order, accounting for the explicit target list.
/// If a row has a more complex expression, leave the original SQL intact.
fn assignments<'a>(
    sql: &str,
    insert: &'a InsertStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Vec<(Token, &'a str, DataType)>, CassieError> {
    let InsertSource::Values(rows) = &insert.source else {
        return Ok(Vec::new());
    };
    let table = super::resolve_relation_path(&insert.table, catalog, context)?;
    let Some(schema) = catalog.get_schema(&table) else {
        return Ok(Vec::new());
    };
    let tokens = tokenize(sql);
    let mut literals = tokens.iter().filter(|token| token.kind == Kind::Literal);
    let mut found = Vec::new();
    for row in rows {
        for (index, expression) in row.iter().enumerate() {
            let Expr::StringLiteral(text) = expression else {
                if expression
                    .any_descendant_or_self(&mut |child| matches!(child, Expr::StringLiteral(_)))
                {
                    return Ok(Vec::new());
                }
                continue;
            };
            let Some(token) = literals
                .next()
                .filter(|token| literal_matches(sql, token, text))
            else {
                return Ok(Vec::new());
            };
            let field = if insert.columns.is_empty() {
                schema.fields.get(index)
            } else {
                insert.columns.get(index).and_then(|name| {
                    schema.fields.iter().find(|field| {
                        crate::sql::ColumnIdentifierPath::reference_matches_stored(
                            name,
                            &field.name,
                        )
                    })
                })
            };
            if let Some(field) = field {
                found.push((*token, text.as_str(), field.data_type.clone()));
            }
        }
    }
    Ok(found)
}

fn literal_matches(sql: &str, token: &Token, text: &str) -> bool {
    token.kind == Kind::Literal
        && token
            .text(sql)
            .strip_prefix('\'')
            .and_then(|value| value.strip_suffix('\''))
            .is_some_and(|literal| literal == text)
}
