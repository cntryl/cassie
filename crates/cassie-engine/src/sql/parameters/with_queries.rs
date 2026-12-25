//! The `WITH` queries that a query can read, so that its parameters take the
//! types of their columns before the names are bound.

use super::inference::infer_parameter_type_oids_query;
use super::{
    AccountedInference, ParameterAdmissionError, ParameterInference, UNKNOWN_PARAMETER_TYPE_OID,
};
use crate::catalog::{Catalog, FunctionInputScope};
use crate::sql::ast::{CommonTableExpression, CteQuery, QueryStatement, SelectStatement};
use crate::sql::binder::cte_bodies::cte_is_modifying;
use crate::sql::{source_field_type_map_with_ctes, FieldTypeMap};
use cassie_runtime::controls::QueryExecutionControls;

/// Infers the parameters in the `WITH` list of `statement`, puts the list in
/// scope and returns the column types of the statement's source. The caller
/// takes the list out of scope when it has read the whole statement.
pub(super) fn enter(
    statement: &SelectStatement,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) -> FieldTypeMap {
    if oids.is_empty() {
        return source_field_type_map_with_ctes(&statement.source, &statement.ctes, catalog);
    }
    for cte in &statement.ctes {
        enter_query(cte, catalog, oids);
    }
    source_field_type_map_with_ctes(&statement.source, &oids.with_queries, catalog)
}

/// Puts the `WITH` list of a write in scope and infers the parameters of every
/// query in it. The caller takes the list out of scope when it has read the
/// whole statement.
pub(super) fn enter_write(
    list: &[CommonTableExpression],
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    if oids.is_empty() {
        return;
    }
    for cte in list {
        enter_query(cte, catalog, oids);
    }
}

/// Infers the parameters of one query of a `WITH` list, with the queries before
/// it in scope, and puts it in scope.
fn enter_query(cte: &CommonTableExpression, catalog: &Catalog, oids: &mut ParameterInference) {
    match &cte.query {
        CteQuery::Simple(body) => {
            if let QueryStatement::Select(select) = &body.statement {
                super::inference::infer_source_select(select, catalog, oids);
            } else {
                infer_parameter_type_oids_query(&body.statement, catalog, oids);
            }
            oids.with_queries.push(cte.clone());
        }
        CteQuery::Recursive {
            base, recursive, ..
        } => {
            infer_parameter_type_oids_query(&base.statement, catalog, oids);
            oids.with_queries.push(cte.clone());
            infer_parameter_type_oids_query(&recursive.statement, catalog, oids);
        }
    }
}

/// Infers the parameters in the data-modifying queries of a `WITH` list, each
/// with the queries before it in scope.
pub(super) fn infer_modifying(
    list: &[CommonTableExpression],
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    if oids.is_empty() || !list.iter().any(cte_is_modifying) {
        return;
    }
    let outer = oids.with_queries.len();
    for cte in list {
        if let (true, CteQuery::Simple(body)) = (cte_is_modifying(cte), &cte.query) {
            infer_parameter_type_oids_query(&body.statement, catalog, oids);
        }
        oids.with_queries.push(cte.clone());
    }
    oids.with_queries.truncate(outer);
}

/// Types the slots of a `SELECT` that are still open by the data-modifying
/// queries of its `WITH` list, which the occurrence fold does not read.
pub(super) fn fill_open_slots(
    mut query: &QueryStatement,
    slots: &mut [i32],
    catalog: &Catalog,
    controls: &QueryExecutionControls,
    scope: Option<&FunctionInputScope<'_>>,
) -> Result<(), ParameterAdmissionError> {
    let open = |oid: &i32| matches!(*oid, 0 | UNKNOWN_PARAMETER_TYPE_OID);
    while let QueryStatement::Explain(explain) = query {
        query = &explain.statement.statement;
    }
    let QueryStatement::Select(select) = query else {
        return Ok(());
    };
    if !slots.iter().any(open) || !select.ctes.iter().any(cte_is_modifying) {
        return Ok(());
    }
    let mut bodies = AccountedInference::new(slots.len(), slots, catalog, controls, scope)?;
    infer_modifying(&select.ctes, catalog, &mut bodies.value);
    bodies.value.finish_pass()?;
    for (slot, oid) in slots.iter_mut().zip(&bodies.value.oids) {
        if open(slot) {
            *slot = *oid;
        }
    }
    Ok(())
}
