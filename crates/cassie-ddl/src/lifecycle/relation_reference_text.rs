//! Text-level rewriting of relation references in stored SQL (`ALTER TABLE` renames).
//!
//! The binder-backed resolution that decides which references name the table
//! stays in the engine; these helpers only read token positions and splice text.

use cassie_core::catalog::scope::{local_name, RelationId};
use cassie_sql::ast::IdentifierPath;

/// Whether `sql` may reference `table`: a chain with `table` as a part, or a bare
/// name directly after `FROM` or `JOIN`.
#[must_use]
pub fn possible_table_reference(sql: &str, table: &str) -> bool {
    let tokens = crate::sql_text_tokens::tokenize(sql);
    crate::sql_text_tokens::chains(sql, &tokens)
        .into_iter()
        .any(|chain| {
            let name_matches = chain.parts.iter().any(|part| {
                let token = tokens[*part];
                token.identifier(sql).is_some_and(|identifier| {
                    if token.text(sql).starts_with('"') {
                        identifier == table
                    } else {
                        identifier.eq_ignore_ascii_case(table)
                    }
                })
            });
            name_matches
                && (chain.parts.len() > 1
                    || chain.parts.first().is_some_and(|first| {
                        first.checked_sub(1).is_some_and(|previous| {
                            tokens[previous].is_keyword(sql, "from")
                                || tokens[previous].is_keyword(sql, "join")
                        })
                    }))
        })
}

/// `sql` with each `(start, end, text)` replacement spliced in, or `None` when there are none.
#[must_use]
pub fn apply_relation_replacements(
    sql: &str,
    replacements: Vec<(usize, usize, String)>,
) -> Option<String> {
    if replacements.is_empty() {
        return None;
    }
    let mut result = String::with_capacity(sql.len());
    let mut copied = 0;
    for (start, end, replacement) in replacements {
        result.push_str(&sql[copied..start]);
        result.push_str(&replacement);
        copied = end;
    }
    result.push_str(&sql[copied..]);
    Some(result)
}

/// Canonical names of a relation rename, split into the parts a rewrite needs.
pub struct RelationRewriteNames {
    /// Local name of the relation being renamed.
    pub target_local: String,
    /// Schema of the new name, when it is known.
    pub next_schema: Option<String>,
    /// Local name of the new relation name.
    pub next_local: String,
    /// Whether the rename moves the relation to another schema.
    pub schema_changed: bool,
}

impl RelationRewriteNames {
    #[must_use]
    /// The names of renaming `target` to `next_relation`.
    pub fn new(target: &str, next_relation: &str) -> Self {
        let target_id = RelationId::parse_canonical(target);
        let next_id = RelationId::parse_canonical(next_relation);
        let target_schema =
            relation_schema(target, target_id.as_ref().map(|id| id.schema.as_str()));
        let next_schema =
            relation_schema(next_relation, next_id.as_ref().map(|id| id.schema.as_str()));
        Self {
            target_local: target_id
                .as_ref()
                .map_or_else(|| local_name(target), |id| id.name.clone()),
            next_schema: next_schema.clone(),
            next_local: next_id
                .as_ref()
                .map_or_else(|| local_name(next_relation), |id| id.name.clone()),
            schema_changed: target_schema != next_schema,
        }
    }
}

fn relation_schema(relation: &str, canonical: Option<&str>) -> Option<String> {
    canonical.map(str::to_string).or_else(|| {
        IdentifierPath::parse(relation).ok().and_then(|path| {
            let components = path.components();
            components
                .len()
                .checked_sub(2)
                .and_then(|index| components.get(index))
                .map(|component| component.value().to_string())
        })
    })
}
