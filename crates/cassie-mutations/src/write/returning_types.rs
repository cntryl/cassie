//! RETURNING column type resolution from a row's projected names.

use cassie_core::types::DataType;
use cassie_sql::column_identifier::ColumnIdentifierPath;

/// Resolve the data type of each projected RETURNING name.
///
/// A name matches a field by exact name first; otherwise it is parsed as a
/// column identifier path and matched against each field's name. A name that
/// matches no field resolves to [`DataType::Null`].
#[must_use]
pub fn returning_data_types<'a, F>(
    names: impl IntoIterator<Item = &'a str>,
    fields: &[F],
    field_name: impl Fn(&F) -> &str,
    field_type: impl Fn(&F) -> &DataType,
) -> Vec<DataType> {
    names
        .into_iter()
        .map(|name| {
            fields
                .iter()
                .find(|field| field_name(field) == name)
                .or_else(|| {
                    let reference = ColumnIdentifierPath::parse(name).ok()?;
                    fields
                        .iter()
                        .find(|field| reference.matches_field_name(field_name(field)))
                })
                .map_or(DataType::Null, |field| field_type(field).clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Field {
        name: String,
        data_type: DataType,
    }

    fn fields() -> Vec<Field> {
        vec![
            Field {
                name: "id".to_string(),
                data_type: DataType::Int,
            },
            Field {
                name: "note".to_string(),
                data_type: DataType::Text,
            },
        ]
    }

    #[test]
    fn should_resolve_exact_field_name_type() {
        // Arrange
        let fields = fields();

        // Act
        let types = returning_data_types(
            ["note"],
            &fields,
            |field| field.name.as_str(),
            |field| &field.data_type,
        );

        // Assert
        assert_eq!(types, vec![DataType::Text]);
    }

    #[test]
    fn should_resolve_unknown_name_as_null() {
        // Arrange
        let fields = fields();

        // Act
        let types = returning_data_types(
            ["missing"],
            &fields,
            |field| field.name.as_str(),
            |field| &field.data_type,
        );

        // Assert
        assert_eq!(types, vec![DataType::Null]);
    }
}
