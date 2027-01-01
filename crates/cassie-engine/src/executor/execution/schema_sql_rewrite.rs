//! Renames a schema inside stored SQL text (views, materialized projections).
//!
//! Only genuine schema qualifiers are rewritten. The parsed statement says
//! which dotted names are relations; a qualifier is renamed when it starts a
//! referenced relation name (`a.t`, `db.a.t`), a function call (`a.f(`) or a
//! cast target (`::a.t`, `AS a.t`). Aliases, column qualifiers and names inside
//! string literals of any form, quoted identifiers or comments are untouched,
//! and bare names fold to lower case the way PostgreSQL reads them.

use std::collections::BTreeSet;

use super::domain_view_dependents::parse_view;
use super::Cassie;
use crate::catalog::ViewMeta;
use crate::sql::ast::QueryStatement;
use cassie_catalog::object_identity::quote_identifier;
use cassie_ddl::lifecycle::schema_qualifier_rewrite::rewrite_schema_qualifiers;
use cassie_ddl::sql_text_tokens::tokenize;

/// The folded identifier parts of every relation the statement reads.
fn referenced_relations(cassie: &Cassie, view: &ViewMeta) -> Option<BTreeSet<Vec<String>>> {
    let parsed = parse_view(cassie, view, &view.query)?;
    let QueryStatement::Select(select) = parsed.statement else {
        return None;
    };
    Some(
        crate::sql::binder::select_referenced_relations(&select)
            .iter()
            .map(|written| {
                let tokens = tokenize(written);
                tokens
                    .iter()
                    .filter_map(|token| token.identifier(written))
                    .collect()
            })
            .collect(),
    )
}

/// The query of `view` with every schema qualifier of `current_local` renamed to `next_local`.
pub(super) fn rewrite_schema_qualified_sql(
    cassie: &Cassie,
    view: &ViewMeta,
    current_local: &str,
    next_local: &str,
) -> String {
    let relations = referenced_relations(cassie, view);
    rewrite_schema_qualifiers(
        &view.query,
        current_local,
        next_local,
        relations.as_ref(),
        &quote_identifier,
    )
}
