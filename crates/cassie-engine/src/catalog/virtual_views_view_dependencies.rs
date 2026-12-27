//! The relation dependencies of a stored view's _RETURN rule.

use std::collections::BTreeSet;

use cassie_binder::BindingContext;
use cassie_catalog::object_identity::stored_relation_oid;
use cassie_catalog::virtual_views::pg::{constraint_oid, relation_oid};
use cassie_catalog::virtual_views::row::{int_value, oid_value, string_value};

use crate::catalog::{relation_belongs_to_database, relation_database_name, Catalog, ViewMeta};
use crate::sql::ast::QueryStatement;
use crate::sql::binder::{
    resolve_relation_name, select_referenced_relations, stored_view_binding_context,
};

use super::VirtualRow;

const PG_CLASS_OID: i64 = 1259;
const PG_REWRITE_OID: i64 = 2618;

pub(super) fn rewrite_rule_oid(view: &ViewMeta) -> i64 {
    constraint_oid(&view.name, "_RETURN")
}

pub(super) fn rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = Vec::new();
    for view in catalog.list_views() {
        if current_database
            .is_some_and(|database| !relation_belongs_to_database(&view.name, database))
        {
            continue;
        }
        let rule = rewrite_rule_oid(&view);
        let owner = relation_oid(catalog, &view.name);
        rows.push(dependency(rule, owner, "i"));
        let database =
            relation_database_name(&view.name).or_else(|| current_database.map(str::to_owned));
        if let Some(database) = database {
            rows.extend(
                relation_dependencies(catalog, &view, &database)
                    .into_iter()
                    .map(|oid| dependency(rule, i64::from(oid), "n")),
            );
        }
    }
    rows
}

fn relation_dependencies(catalog: &Catalog, view: &ViewMeta, database: &str) -> BTreeSet<u32> {
    let has_stored_scope = !view.function_dependency_database.is_empty();
    if has_stored_scope
        && !view
            .function_dependency_database
            .eq_ignore_ascii_case(database)
    {
        return BTreeSet::new();
    }
    let mut create_context = BindingContext::scoped(
        database.to_owned(),
        view.function_dependency_search_path.clone(),
    );
    create_context.enforce_database_scope = !catalog.list_namespaces().is_empty();
    let Ok(parsed) = crate::sql::parse_statement_in_catalog(catalog, &create_context, &view.query)
    else {
        return BTreeSet::new();
    };
    let QueryStatement::Select(select) = parsed.statement else {
        return BTreeSet::new();
    };

    let relations = select_referenced_relations(&select);
    let context =
        stored_view_binding_context(catalog, database, view, &relations).unwrap_or(create_context);
    relations
        .into_iter()
        // A legacy view without an original search path cannot prove what an
        // unqualified reference means. Its recorded database-qualified names
        // still identify their own relations.
        .filter(|raw| has_stored_scope || relation_database_name(raw).is_some())
        .filter_map(|raw| resolve_relation_name(&raw, catalog, &context).ok())
        .filter(|relation| relation_belongs_to_database(relation, database))
        .filter_map(|relation| stored_relation_oid(catalog, &relation))
        .collect()
}

fn dependency(rule: i64, relation: i64, kind: &str) -> VirtualRow {
    vec![
        oid_value("classid", PG_REWRITE_OID),
        oid_value("objid", rule),
        int_value("objsubid", 0),
        oid_value("refclassid", PG_CLASS_OID),
        oid_value("refobjid", relation),
        int_value("refobjsubid", 0),
        string_value("deptype", kind),
    ]
}
