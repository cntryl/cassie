use super::{Cassie, CassieSession, FieldConstraint};
use crate::types::DataType;
use cassie_runtime::CassieError;

pub(super) fn apply_default_values(
    app: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    payload: &mut serde_json::Value,
    constraints: &[FieldConstraint],
) -> Result<(), CassieError> {
    let object = payload.as_object_mut().ok_or_else(|| {
        CassieError::InvalidVector("document payload must be a JSON object".to_string())
    })?;

    crate::sql::definition_guard::constraints(constraints)?;
    for constraint in constraints {
        if object.contains_key(&constraint.field) {
            continue;
        }

        if let Some(sequence) = constraint.default_sequence.as_deref() {
            if let Some(session) = session {
                session.admit_sequence_projection_effect()?;
            }
            let value = app.midge.with_sequence_update_gate(sequence, || {
                let (value, updated) =
                    app.midge.update_sequence_retrying(sequence, |metadata| {
                        metadata.advance().map_err(Into::into)
                    })?;
                let history = session.map_or(Ok(()), |session| {
                    session.record_sequence_value(&updated.name, updated.object_id, value, true)
                });
                if !app.midge.is_private_sequence(&updated)? {
                    app.publication_catalog.update_sequence_cursor(&updated);
                    if let Some(session) = session {
                        session.mirror_published_sequence_cursor(&updated);
                    }
                }
                history?;
                Ok::<_, CassieError>(value)
            })?;
            let value = if is_character_column(app, collection, &constraint.field) {
                serde_json::Value::String(value.to_string())
            } else {
                serde_json::Value::Number(value.into())
            };
            object.insert(constraint.field.clone(), value);
        } else if let Some(default) = &constraint.default_value {
            object.insert(constraint.field.clone(), default.clone());
        } else if let Some(value) = constraint
            .default_expression
            .as_deref()
            .and_then(crate::catalog::evaluate_volatile_default)
        {
            object.insert(constraint.field.clone(), value);
        }
    }

    Ok(())
}

/// Whether a sequence value is stored as text in `field`, as after
/// `ALTER COLUMN ... TYPE TEXT` on a serial column.
fn is_character_column(app: &Cassie, collection: &str, field: &str) -> bool {
    app.catalog.inspect_collection_schema(collection, |schema| {
        schema.fields.iter().any(|entry| {
            entry.name == field
                && matches!(
                    entry.data_type,
                    DataType::Name
                        | DataType::Text
                        | DataType::Char { .. }
                        | DataType::Varchar { .. }
                )
        })
    }) == Some(true)
}

impl Cassie {
    /// The value `column = DEFAULT` assigns to `field`, or `None` when the
    /// column has no default (SQL NULL).
    ///
    /// # Errors
    ///
    /// Returns an error when a sequence default cannot advance.
    pub(crate) fn column_default_json(
        &self,
        collection: &str,
        field: &str,
        session: Option<&CassieSession>,
    ) -> Result<Option<serde_json::Value>, CassieError> {
        let constraints = self
            .catalog
            .get_constraints(collection)
            .into_iter()
            .filter(|constraint| constraint.field == field)
            .collect::<Vec<_>>();
        let mut payload = serde_json::Value::Object(serde_json::Map::new());
        apply_default_values(self, session, collection, &mut payload, &constraints)?;
        Ok(payload
            .get(field)
            .cloned()
            .or_else(|| self.domain_default_json(collection, field)))
    }
}

impl Cassie {
    /// `payload` with every missing column default applied, as the proposed
    /// row `EXCLUDED` names in `INSERT ... ON CONFLICT DO UPDATE`.
    ///
    /// # Errors
    ///
    /// Returns an error when a sequence default cannot advance.
    pub(crate) fn payload_with_column_defaults(
        &self,
        collection: &str,
        payload: &serde_json::Value,
        session: Option<&CassieSession>,
    ) -> Result<serde_json::Value, CassieError> {
        self.apply_insert_defaults(collection, payload.clone(), &[], session)
    }

    /// Applies defaults while treating listed JSON fields as explicit SQL NULL.
    ///
    /// # Errors
    ///
    /// Returns an error when a sequence default cannot advance.
    pub(crate) fn apply_insert_defaults(
        &self,
        collection: &str,
        mut payload: serde_json::Value,
        explicit_json_nulls: &[&str],
        session: Option<&CassieSession>,
    ) -> Result<serde_json::Value, CassieError> {
        let object = payload.as_object_mut().ok_or_else(|| {
            CassieError::InvalidVector("document payload must be a JSON object".to_string())
        })?;
        for field in explicit_json_nulls {
            object.insert((*field).to_string(), serde_json::Value::Null);
        }
        let constraints = self.catalog.get_constraints(collection);
        if !constraints.is_empty() {
            apply_default_values(self, session, collection, &mut payload, &constraints)?;
        }
        self.apply_domain_defaults(collection, &mut payload)?;
        if let Some(object) = payload.as_object_mut() {
            for field in explicit_json_nulls {
                object.remove(*field);
            }
        }
        Ok(payload)
    }
}
