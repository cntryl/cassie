//! The `WITH` queries that a query can read, so that its parameters take the
//! types of their columns before the names are bound.

use super::inference::infer_parameter_type_oids_query;
use super::ParameterInference;
use crate::sql::ast::{CteQuery, SelectStatement};
use crate::sql::{source_field_type_map_with_ctes, FieldTypeMap};

/// Infers the parameters in the `WITH` list of `statement`, puts the list in
/// scope and returns the column types of the statement's source. The caller
/// takes the list out of scope when it has read the whole statement.
pub(super) fn enter(
    statement: &SelectStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) -> FieldTypeMap {
    if oids.is_empty() {
        return source_field_type_map_with_ctes(&statement.source, &statement.ctes, catalog);
    }
    for cte in &statement.ctes {
        match &cte.query {
            CteQuery::Simple(body) => {
                infer_parameter_type_oids_query(&body.statement, catalog, oids);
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
    source_field_type_map_with_ctes(&statement.source, &oids.with_queries, catalog)
}
