//! `regtype` input and output for user-defined types.

use super::ObjectScope;
use crate::builtin_identity::builtin_identities;
use crate::object_identity::strip_array_dimensions;
use cassie_core::catalog::identifier::qualified_name;
use cassie_core::types::ObjectIdentifierError;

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
        Ok(crate::user_types::resolve_user_type_identifier(
            self.catalog,
            self.scope.database,
            &search_order,
            schema.map(|schema| schema.value.as_str()),
            &name.value,
            is_array,
        ))
    }

    /// Whether the type's bare name finds it on the search path. `None` for an
    /// unknown `oid`.
    #[must_use]
    pub fn type_is_visible(&self, oid: u32) -> Option<bool> {
        if builtin_identities().type_by_oid(oid).is_some() {
            return Some(true);
        }
        let database = self.scope.database;
        let search_order = self.scope.relation_search_order();
        if let Some((schema, local, _)) =
            crate::user_types::user_type_parts(self.catalog, database, oid)
        {
            return Some(crate::user_types::user_type_is_visible(
                self.catalog,
                database,
                &search_order,
                &schema,
                &local,
            ));
        }
        // The installed vector type belongs to the schema of its extension.
        let extension = self.catalog.get_extension(database, "vector")?;
        (extension.vector_type_object_id.and_then(super::normal_oid) == Some(oid)).then(|| {
            let schema = crate::catalog::local_name(&extension.schema);
            search_order
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(&schema))
        })
    }

    /// `regtype` output for a user type, qualified when `search_path` hides it.
    pub(super) fn user_type_label(&self, oid: u32) -> Option<String> {
        let search_order = self.scope.relation_search_order();
        crate::user_types::user_type_label(self.catalog, self.scope.database, &search_order, oid)
    }
}

#[cfg(test)]
#[path = "user_types_tests.rs"]
mod tests;
