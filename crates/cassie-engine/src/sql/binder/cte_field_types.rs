//! The types of the joined columns that `WITH` queries declare.

use super::{CteScope, QuerySource};
use crate::sql::ColumnIdentifierPath;

/// Adds the types of the columns that the `WITH` queries joined in `source`
/// declare, which a lookup by name alone could take from another relation.
pub(super) fn add(
    source: &QuerySource,
    scope: &CteScope<'_>,
    field_types: &mut crate::sql::FieldTypeMap,
) {
    let (name, qualifier, names) = match source {
        QuerySource::Join { left, right, .. } => {
            add(left, scope, field_types);
            add(right, scope, field_types);
            return;
        }
        QuerySource::TableSample { source, .. } => {
            return add(source, scope, field_types);
        }
        QuerySource::Cte(name) => (name, crate::sql::cte_identity::qualifier(name), &[][..]),
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => match source.as_ref() {
            QuerySource::Cte(name) => (
                name,
                cassie_binder::aliases::qualifier(alias),
                column_aliases.as_slice(),
            ),
            _ => return,
        },
        _ => return,
    };
    let Some(binding) = scope.get(name) else {
        return;
    };
    for (index, field) in binding.row_fields.iter().enumerate() {
        if binding.identities.contains(&index) {
            continue;
        }
        let physical = ColumnIdentifierPath::stored_field_key(&field.name);
        let visible = names.get(index).unwrap_or(&physical);
        field_types.insert(visible.clone(), field.data_type.clone());
        field_types.insert(format!("{qualifier}.{visible}"), field.data_type.clone());
        field_types.insert(format!("{qualifier}.{physical}"), field.data_type.clone());
    }
}
