use std::collections::BTreeMap;

use cassie_core::catalog::declarations::IndexKind;
use cassie_sql::ast::{Expr, QueryStatement};
use cassie_sql::catalog_declarations::IndexMeta;

pub(crate) fn statement(sql: &str) -> QueryStatement {
    cassie_sql::parse_statement(sql)
        .unwrap_or_else(|error| panic!("invalid planner benchmark SQL {sql}: {error:?}"))
        .statement
}

pub(crate) fn index(name: &str, fields: &[&str], kind: IndexKind) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: "records".into(),
        name: name.into(),
        field: fields.first().copied().unwrap_or_default().into(),
        fields: fields.iter().map(|field| (*field).into()).collect(),
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind,
        unique: false,
        options: BTreeMap::new(),
    }
}

pub(crate) fn filter(sql: &str) -> Expr<()> {
    let QueryStatement::Select(select) = statement(sql) else {
        panic!("benchmark filter requires a SELECT");
    };
    select.filter.expect("benchmark fixture has a filter")
}
