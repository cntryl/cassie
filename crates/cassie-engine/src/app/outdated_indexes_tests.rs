use super::current_name;
use crate::types::{DataType, FieldSchema, Schema};
use cassie_storage::row_blob::RowSchema;

/// Columns with their present name, a name they had before, and whether they
/// were dropped.
fn table(columns: &[(&str, &str, bool)]) -> RowSchema {
    let fields = columns.iter().map(|(name, _, _)| FieldSchema {
        name: (*name).to_owned(),
        data_type: DataType::Text,
        nullable: true,
    });
    let mut schema = RowSchema::from_schema(&Schema {
        fields: fields.collect(),
    });
    for (field, (_, alias, retired)) in schema.fields.iter_mut().zip(columns) {
        field.aliases.push((*alias).to_owned());
        field.retired = *retired;
    }
    schema
}

#[test]
fn should_follow_a_rename_only_when_one_column_had_the_name() {
    // Arrange
    let cases = [
        (
            table(&[("eMail", "Mail", false), ("n", "m", false)]),
            Some("eMail"),
        ),
        (table(&[("eMail", "mail", false)]), None),
        (table(&[("eMail", "Mail", true)]), None),
        (table(&[("a", "Mail", false), ("b", "Mail", false)]), None),
        (table(&[("a", "Mail", false), ("Mail", "b", true)]), None),
    ];

    for (row_schema, expected) in cases {
        // Act
        let name = current_name("Mail", &row_schema);

        // Assert
        assert_eq!(name, expected, "{row_schema:?}");
    }
}
