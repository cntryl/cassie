//! `regtype` input and output for user-defined types.

use super::ObjectScope;
use crate::types::ObjectIdentifierError;
use cassie_catalog::object_identity::strip_array_dimensions;
use cassie_core::catalog::identifier::qualified_name;

impl ObjectScope<'_> {
    /// A user type named by `text`, including its scalar or array OID.
    pub(super) fn resolve_user_type(
        &self,
        text: &str,
    ) -> Result<Option<u32>, ObjectIdentifierError> {
        let (base, is_array) = strip_array_dimensions(text)?;
        let Ok(parts) = qualified_name(base) else {
            return Ok(None);
        };
        let (schema, name) = match parts.as_slice() {
            [name] => (None, name),
            [schema, name] => (Some(schema), name),
            [database, schema, name] => {
                if !database.value.eq_ignore_ascii_case(self.scope.database) {
                    return Err(ObjectIdentifierError::CrossDatabase(text.to_string()));
                }
                (Some(schema), name)
            }
            _ => {
                return Err(ObjectIdentifierError::ImproperQualifiedName(
                    text.to_string(),
                ))
            }
        };
        let search_order = self.scope.relation_search_order();
        Ok(cassie_catalog::user_types::resolve_user_type_identifier(
            self.catalog,
            self.scope.database,
            &search_order,
            schema.map(|schema| schema.value.as_str()),
            &name.value,
            is_array,
        ))
    }

    /// `regtype` output for a user type, qualified when `search_path` hides it.
    pub(super) fn user_type_label(&self, oid: u32) -> Option<String> {
        let search_order = self.scope.relation_search_order();
        cassie_catalog::user_types::user_type_label(
            self.catalog,
            self.scope.database,
            &search_order,
            oid,
        )
    }
}

#[cfg(test)]
#[path = "user_types_tests.rs"]
mod tests;
