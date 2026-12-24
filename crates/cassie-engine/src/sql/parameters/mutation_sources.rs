//! The columns that the parameters of an `UPDATE` or `DELETE` can meet.

use super::ParameterInference;
use crate::catalog::Catalog;
use crate::sql::ast::{CommonTableExpression, MutationSource};
use crate::sql::source_types::mutation_source_field_type_map;
use crate::sql::{field_type_map, FieldTypeMap};
use cassie_catalog::FieldMeta;

/// The columns of the target, and those of the `FROM` or `USING` source under
/// their qualified names. A bare name that both have is the target's.
pub(super) fn field_types(
    target: &[FieldMeta],
    source: Option<&MutationSource>,
    list: &[CommonTableExpression],
    catalog: &Catalog,
    oids: &ParameterInference,
) -> FieldTypeMap {
    let target = field_type_map(target.iter());
    let Some(source) = source.filter(|_| !oids.is_empty()) else {
        return target;
    };
    let visible = [oids.with_queries.as_slice(), list].concat();
    let mut fields = mutation_source_field_type_map(&source.source, &visible, catalog);
    fields.extend(target);
    fields
}
