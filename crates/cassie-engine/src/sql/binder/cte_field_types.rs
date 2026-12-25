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
    let mut visible_index = 0;
    for (index, field) in binding.row_fields.iter().enumerate() {
        if binding.identities.contains(&index) {
            continue;
        }
        let physical = ColumnIdentifierPath::stored_field_key(&field.name);
        let visible = names.get(visible_index).unwrap_or(&physical);
        visible_index += 1;
        field_types.insert(visible.clone(), field.data_type.clone());
        field_types.insert(format!("{qualifier}.{visible}"), field.data_type.clone());
        field_types.insert(format!("{qualifier}.{physical}"), field.data_type.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CteBinding, CteScope};
    use super::add;
    use crate::sql::ast::QuerySource;
    use crate::types::{DataType, FieldSchema};

    #[test]
    fn should_align_partial_cte_aliases_after_a_hidden_identity() {
        // Arrange
        let binding = CteBinding {
            visible: vec!["renamed".to_owned(), "tail".to_owned()],
            row_fields: vec![
                FieldSchema {
                    name: "\0cassie_hidden_source_identity".to_owned(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "value".to_owned(),
                    data_type: DataType::Int,
                    nullable: true,
                },
                FieldSchema {
                    name: "tail".to_owned(),
                    data_type: DataType::BigInt,
                    nullable: true,
                },
            ],
            identities: vec![0],
        };
        let scope = std::iter::once(("source".to_owned(), binding)).collect::<CteScope<'_>>();
        let source = QuerySource::Aliased {
            source: Box::new(QuerySource::Cte("source".to_owned())),
            alias: "s".to_owned(),
            column_aliases: vec!["renamed".to_owned()],
        };
        let mut types = std::collections::HashMap::new();

        // Act
        add(&source, &scope, &mut types);

        // Assert
        let qualifier = cassie_binder::aliases::qualifier("s");
        assert_eq!(types.get("renamed"), Some(&DataType::Int));
        assert_eq!(
            types.get(&format!("{qualifier}.renamed")),
            Some(&DataType::Int)
        );
        assert_eq!(types.get("tail"), Some(&DataType::BigInt));
        assert_eq!(
            types.get(&format!("{qualifier}.tail")),
            Some(&DataType::BigInt)
        );
        assert!(!types.contains_key("\0cassie_hidden_source_identity"));
    }
}
