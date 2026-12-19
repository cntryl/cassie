//! Field-selection rewrites for a composite type's `RENAME ATTRIBUTE` (#828).
//!
//! A view keeps its definition as SQL text, so renaming an attribute must
//! rewrite each `(expr).attribute` selection in that text. The quoting of the
//! new identifiers is supplied by the caller, so the catalog's identifier rules
//! stay with the catalog.

use std::collections::BTreeSet;

use crate::sql_text_tokens::{chains, tokenize, Token};

/// The outcome of renaming the field selections of one view definition.
#[derive(Debug, PartialEq, Eq)]
pub struct FieldRename {
    /// The rewritten definition, when any `(expr).from` was renamed.
    pub query: Option<String>,
    /// Whether a `.from` reference that is not a parenthesized field
    /// selection remains, so the rewrite cannot prove the view keeps working.
    pub ambiguous: bool,
}

/// Renames each `(expr).from` field selection in `sql` to `(expr).to`, quoting
/// the new names with `quote`. An
/// unaliased select-list item keeps its output column name with `AS from`, as
/// PostgreSQL's view keeps the column names it was created with.
///
/// `plain_qualifiers` are the folded names and aliases of the base tables the
/// view reads: `qualifier.from` there names a column of that table, never an
/// attribute of a composite value, so it neither needs a rewrite nor makes the
/// view ambiguous.
#[must_use]
pub fn rename_field_selections(
    sql: &str,
    from: &str,
    to: &str,
    plain_qualifiers: &BTreeSet<String>,
    quote: &dyn Fn(&str) -> String,
) -> FieldRename {
    let tokens = tokenize(sql);
    let ambiguous = names_other_reference(sql, &tokens, from, plain_qualifiers);
    let mut rewritten = String::with_capacity(sql.len() + 16);
    let mut copied = 0;
    let mut changed = false;
    let mut depth = 0_usize;
    let mut past_select_list = false;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_punct(sql, b'(') {
            depth += 1;
        } else if token.is_punct(sql, b')') {
            depth = depth.saturating_sub(1);
            let Some(name) = field_after_parenthesis(sql, &tokens, index, from) else {
                continue;
            };
            rewritten.push_str(&sql[copied..name.start]);
            rewritten.push_str(&quote(to));
            let ends_item = tokens
                .get(index + 3)
                .is_none_or(|next| next.is_punct(sql, b',') || next.is_keyword(sql, "from"));
            if depth == 0 && !past_select_list && ends_item {
                rewritten.push_str(" AS ");
                rewritten.push_str(&quote(from));
            }
            copied = name.end;
            changed = true;
        } else if depth == 0 && token.is_keyword(sql, "from") {
            past_select_list = true;
        }
    }
    let query = changed.then(|| {
        rewritten.push_str(&sql[copied..]);
        rewritten
    });
    FieldRename { query, ambiguous }
}

/// The attribute token of `(expr).attribute` when the parenthesis at `close`
/// ends a parenthesized expression that selects `from`.
fn field_after_parenthesis(sql: &str, tokens: &[Token], close: usize, from: &str) -> Option<Token> {
    if !tokens.get(close + 1)?.is_punct(sql, b'.') {
        return None;
    }
    let name = *tokens.get(close + 2)?;
    (name.identifier(sql).as_deref() == Some(from)).then_some(name)
}

/// Whether a dotted reference to `from` other than a parenthesized field
/// selection or a column of a base table of the view remains.
#[must_use]
pub fn names_other_reference(
    sql: &str,
    tokens: &[Token],
    from: &str,
    plain_qualifiers: &BTreeSet<String>,
) -> bool {
    chains(sql, tokens).iter().any(|chain| {
        let [first, .., last] = chain.parts.as_slice() else {
            return false;
        };
        tokens[*last].identifier(sql).as_deref() == Some(from)
            && tokens[*first]
                .identifier(sql)
                .is_none_or(|qualifier| !plain_qualifiers.contains(&qualifier))
    })
}

/// Whether `sql` selects `attribute` from a composite value: `(expr).attribute`
/// or a dotted reference whose qualifier is not a base table of the view.
#[must_use]
pub fn selects_attribute(
    sql: &str,
    attribute: &str,
    plain_qualifiers: &BTreeSet<String>,
) -> bool {
    let tokens = tokenize(sql);
    (0..tokens.len()).any(|index| {
        tokens[index].is_punct(sql, b')')
            && field_after_parenthesis(sql, &tokens, index, attribute).is_some()
    }) || names_other_reference(sql, &tokens, attribute, plain_qualifiers)
}


#[cfg(test)]
#[path = "composite_field_rename_tests.rs"]
mod tests;
