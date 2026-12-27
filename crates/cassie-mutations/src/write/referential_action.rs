//! Foreign-key `ON DELETE` / `ON UPDATE` action decisions for dependent rows.

/// The referential action a foreign key declares for a delete or update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignKeyAction {
    /// `CASCADE`: propagate the delete or key change to referencing rows.
    Cascade,
    /// `SET NULL`: store SQL NULL in the referencing column.
    SetNull,
    /// `SET DEFAULT`: store the referencing column's default value.
    SetDefault,
    /// `NO ACTION`: reject the change when referencing rows remain.
    NoAction,
    /// `RESTRICT`: reject the change immediately when referencing rows exist.
    Restrict,
}

impl ForeignKeyAction {
    /// Parse a stored action keyword; a missing or unknown keyword is `NO ACTION`.
    #[must_use]
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("NO ACTION").to_ascii_uppercase().as_str() {
            "CASCADE" => Self::Cascade,
            "SET NULL" => Self::SetNull,
            "SET DEFAULT" => Self::SetDefault,
            "RESTRICT" => Self::Restrict,
            _ => Self::NoAction,
        }
    }

    /// The JSON value stored in the referencing field by this action.
    ///
    /// `SET DEFAULT` stores the column default (or JSON null when none is
    /// declared); every other action stores JSON null.
    #[must_use]
    pub fn update_value(self, default_value: Option<&serde_json::Value>) -> serde_json::Value {
        if self == Self::SetDefault {
            default_value.cloned().unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::Value::Null
        }
    }
}

/// The message reported when a referenced row is still referenced by a
/// `NO ACTION` or `RESTRICT` foreign key.
#[must_use]
pub fn referenced_row_message(
    constraint_name: &str,
    child_table: &str,
    table: &str,
    reference_field: &str,
) -> String {
    format!(
        "foreign key constraint '{constraint_name}' on '{child_table}' still references '{table}.{reference_field}'"
    )
}

/// The detail of a refused change of a parent key. `columns` is a list with `, `
/// between the names.
#[must_use]
pub fn referenced_key_detail(
    columns: &str,
    values: &[&serde_json::Value],
    child_table: &str,
) -> String {
    format!(
        "{} is still referenced from table \"{}\".",
        cassie_runtime::key_text(columns, values),
        cassie_core::catalog::scope::local_name(child_table)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_parse_missing_action_as_no_action() {
        // Arrange
        let raw = None;

        // Act
        let action = ForeignKeyAction::parse(raw);

        // Assert
        assert_eq!(action, ForeignKeyAction::NoAction);
    }

    #[test]
    fn should_parse_action_keywords_case_insensitively() {
        // Arrange
        let raw = Some("set null");

        // Act
        let action = ForeignKeyAction::parse(raw);

        // Assert
        assert_eq!(action, ForeignKeyAction::SetNull);
    }

    #[test]
    fn should_store_declared_default_for_set_default() {
        // Arrange
        let default = serde_json::json!("fallback");

        // Act
        let value = ForeignKeyAction::SetDefault.update_value(Some(&default));

        // Assert
        assert_eq!(value, serde_json::json!("fallback"));
    }

    #[test]
    fn should_store_json_null_for_set_default_without_default() {
        // Arrange
        let default = None;

        // Act
        let value = ForeignKeyAction::SetDefault.update_value(default);

        // Assert
        assert_eq!(value, serde_json::Value::Null);
    }
}
