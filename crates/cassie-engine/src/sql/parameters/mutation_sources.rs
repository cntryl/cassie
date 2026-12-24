//! The columns that the parameters of an `UPDATE`, `DELETE` or `MERGE` can
//! meet, and the parameters inside their source.

use super::inference::infer_source_parameter_type_oids;
use super::ParameterInference;
use crate::catalog::Catalog;
use crate::sql::ast::MutationSource;
use crate::sql::source_types::mutation_source_field_type_map;
use crate::sql::{field_type_map, FieldTypeMap};
use cassie_catalog::FieldMeta;

/// The columns of the target, and those of the `FROM` or `USING` source under
/// their qualified names. A bare name that both have is the target's.
pub(super) fn field_types(
    target: &[FieldMeta],
    source: Option<&MutationSource>,
    catalog: &Catalog,
    oids: &ParameterInference,
) -> FieldTypeMap {
    let target = field_type_map(target.iter());
    let Some(source) = source.filter(|_| !oids.is_empty()) else {
        return target;
    };
    let mut fields = mutation_source_field_type_map(&source.source, &oids.with_queries, catalog);
    fields.extend(target);
    fields
}

/// Infers the parameters that the source itself holds, as in
/// `FROM (SELECT ... WHERE id = $1) s`.
pub(super) fn infer(
    source: Option<&MutationSource>,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    let Some(source) = source.filter(|_| !oids.is_empty()) else {
        return;
    };
    let fields = mutation_source_field_type_map(&source.source, &oids.with_queries, catalog);
    infer_source_parameter_type_oids(&source.source, &fields, catalog, oids);
}
