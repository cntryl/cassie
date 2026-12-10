use crate::sql::ast::{Expr, ParsedStatement, QueryStatement, SelectItem};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::mem::discriminant;

#[cfg(test)]
#[path = "failure_fingerprint_tests.rs"]
mod tests;

const MAX_SHAPE_ITEMS: usize = 64;

/// A coarse SELECT shape. Only AST tags and clause sizes enter the hash, so
/// SQL values and identifiers have no representation in the event.
pub(super) fn statement_shape(parsed: &ParsedStatement) -> Option<u64> {
    let select = match &parsed.statement {
        QueryStatement::Select(select) => select,
        QueryStatement::Explain(explain) => match &explain.statement.statement {
            QueryStatement::Select(select) => select,
            _ => return None,
        },
        _ => return None,
    };
    if select.projection.len() > MAX_SHAPE_ITEMS {
        return None;
    }

    let mut hash = DefaultHasher::new();
    discriminant(&parsed.statement).hash(&mut hash);
    discriminant(&select.source).hash(&mut hash);
    select.projection.len().hash(&mut hash);
    for item in &select.projection {
        discriminant(item).hash(&mut hash);
        if let SelectItem::Expr { expr, .. } = item {
            hash_expression(expr, &mut hash);
        }
    }
    select.distinct.hash(&mut hash);
    select.distinct_on.len().hash(&mut hash);
    select.ctes.len().hash(&mut hash);
    select.group_by.len().hash(&mut hash);
    select.order.len().hash(&mut hash);
    select.set.is_some().hash(&mut hash);
    for clause in [
        &select.filter,
        &select.having,
        &select.limit,
        &select.offset,
    ] {
        clause.is_some().hash(&mut hash);
        if let Some(expr) = clause {
            hash_expression(expr, &mut hash);
        }
    }
    Some(hash.finish())
}

fn hash_expression(expr: &Expr, hash: &mut DefaultHasher) {
    discriminant(expr).hash(hash);
    if let Expr::Binary { left, op, right } = expr {
        discriminant(op).hash(hash);
        discriminant(left.as_ref()).hash(hash);
        discriminant(right.as_ref()).hash(hash);
    }
}
