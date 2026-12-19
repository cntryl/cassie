//! Rewrites the schema qualifier of relation, function and type references in
//! stored SQL text when a schema is renamed.

use std::collections::BTreeSet;

use crate::sql_text_tokens::{chains, tokenize, Token};

/// Whether `sql` names a relation or function under the qualifier `schema`,
/// outside string literals, quoted identifiers and comments.
#[must_use]
pub fn mentions_schema_qualifier(sql: &str, schema: &str) -> bool {
    let tokens = tokenize(sql);
    chains(sql, &tokens).into_iter().any(|chain| {
        (0..chain.parts.len().saturating_sub(1)).any(|part| {
            let token = tokens[chain.parts[part]];
            token.identifier(sql).is_some_and(|identifier| {
                if token.text(sql).starts_with('"') {
                    identifier == schema
                } else {
                    identifier.eq_ignore_ascii_case(schema)
                }
            })
        })
    })
}

/// Whether the chain at `parts` (token indexes) qualifies a relation, function
/// or type whose schema part is at `schema_part`.
fn qualifies_object(
    sql: &str,
    tokens: &[Token],
    parts: &[usize],
    schema_part: usize,
    relations: Option<&BTreeSet<Vec<String>>>,
    folded: &[String],
) -> bool {
    let name_part = schema_part + 1;
    let Some(&name_token) = parts.get(name_part) else {
        return false;
    };
    let Some(relations) = relations else {
        // No parsed form: any dotted chain led by the schema is a qualifier.
        return true;
    };
    let last_prefix = &folded[..=name_part];
    relations.contains(last_prefix)
        || tokens
            .get(name_token + 1)
            .is_some_and(|next| next.is_punct(sql, b'('))
        || is_cast_target(sql, tokens, parts[0])
}

/// Whether the token at `first` starts a cast target name.
fn is_cast_target(sql: &str, tokens: &[Token], first: usize) -> bool {
    first >= 1
        && (tokens[first - 1].is_keyword(sql, "as")
            || (first >= 2
                && tokens[first - 1].is_punct(sql, b':')
                && tokens[first - 2].is_punct(sql, b':')))
}

fn spelled_like(
    original: &Token,
    sql: &str,
    next_local: &str,
    quote: &dyn Fn(&str) -> String,
) -> String {
    let bare = next_local
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && next_local
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$');
    if bare && !original.text(sql).starts_with('"') {
        next_local.to_owned()
    } else {
        quote(next_local)
    }
}

/// `raw` with every schema qualifier of `current_local` renamed to `next_local`.
/// `relations` are the folded parts of the relations the statement reads, or
/// `None` when the text has no parsed form.
#[must_use]
pub fn rewrite_schema_qualifiers(
    raw: &str,
    current_local: &str,
    next_local: &str,
    relations: Option<&BTreeSet<Vec<String>>>,
    quote: &dyn Fn(&str) -> String,
) -> String {
    let tokens = tokenize(raw);
    let mut rewritten = String::with_capacity(raw.len());
    let mut copied = 0;
    for chain in chains(raw, &tokens) {
        let folded = chain
            .parts
            .iter()
            .filter_map(|&index| tokens[index].identifier(raw))
            .collect::<Vec<_>>();
        for schema_part in [0, 1] {
            let matches = folded.get(schema_part).is_some_and(|part| {
                if tokens[chain.parts[schema_part]].text(raw).starts_with('"') {
                    part == current_local
                } else {
                    part.eq_ignore_ascii_case(current_local)
                }
            });
            if !matches
                || !qualifies_object(raw, &tokens, &chain.parts, schema_part, relations, &folded)
            {
                continue;
            }
            let token = tokens[chain.parts[schema_part]];
            rewritten.push_str(&raw[copied..token.start]);
            rewritten.push_str(&spelled_like(&token, raw, next_local, quote));
            copied = token.end;
            break;
        }
    }
    rewritten.push_str(&raw[copied..]);
    rewritten
}
