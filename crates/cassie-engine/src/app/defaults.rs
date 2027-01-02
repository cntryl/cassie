use std::sync::Arc;

use super::{Cassie, CassieSession, FieldConstraint};
use crate::catalog::{SequenceError, SequenceMeta};
use crate::types::extended::temporal::TemporalSession;
use crate::types::DataType;
use cassie_catalog::FieldMeta;
use cassie_runtime::controls::QueryExecutionControls;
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
            let value = app.draw_default_value(session, sequence)?;
            let value = sequence_value(
                value,
                is_character_column(app, collection, &constraint.field),
            );
            object.insert(constraint.field.clone(), value);
        } else if let Some(kind) = json_default(app, collection, constraint) {
            if kind == cassie_sql::default_expression::JsonNullDefault::Document {
                object.insert(constraint.field.clone(), serde_json::Value::Null);
            }
        } else if let Some(default) = &constraint.default_value {
            object.insert(constraint.field.clone(), default.clone());
        } else if let Some(expression) = constraint.default_expression.as_deref() {
            if let Some(value) =
                expression_default(app, session, collection, &constraint.field, expression)?
            {
                object.insert(constraint.field.clone(), value);
            }
        }
    }

    Ok(())
}

fn json_default(
    app: &Cassie,
    collection: &str,
    constraint: &FieldConstraint,
) -> Option<cassie_sql::default_expression::JsonNullDefault> {
    if constraint
        .default_value
        .as_ref()
        .is_some_and(|value| !value.is_null())
        || (constraint.default_value.is_none() && constraint.default_expression.is_none())
    {
        return None;
    }
    let data_type = app.catalog.field_type(collection, &constraint.field)?;
    crate::catalog::column_defaults::json_default(constraint, &data_type)
}

/// The value of the volatile default `expression` of `field` for one row.
fn expression_default(
    app: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    field: &str,
    expression: &str,
) -> Result<Option<serde_json::Value>, CassieError> {
    let data_type = app
        .catalog
        .field_type(collection, field)
        .unwrap_or(DataType::Text);
    if let Some(value) = crate::catalog::evaluate_volatile_default(
        expression,
        &data_type,
        &Cassie::statement_clock(session),
    ) {
        return Ok(Some(value));
    }
    let expression = crate::sql::parser::parse_expression(expression)
        .map_err(|error| CassieError::Parse(error.to_string()))?;
    let value = crate::executor::filter::evaluate_expr_value(
        &Vec::<(crate::types::ColumnName, crate::types::Value)>::new(),
        &expression,
        &[],
        None,
        &std::collections::HashMap::new(),
        session,
        None,
    )
    .map_err(CassieError::from)?;
    crate::executor::value_to_json_for_field(field, &value, &data_type, session)
        .map(Some)
        .map_err(CassieError::from)
}

/// Whether a sequence value is stored as text in `field`, as after
/// `ALTER COLUMN ... TYPE TEXT` on a serial column.
fn is_character_column(app: &Cassie, collection: &str, field: &str) -> bool {
    app.catalog.inspect_collection_schema(collection, |schema| {
        schema
            .fields
            .iter()
            .any(|entry| entry.name == field && is_character_type(&entry.data_type))
    }) == Some(true)
}

fn is_character_type(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    )
}

fn sequence_value(value: i64, as_text: bool) -> serde_json::Value {
    if as_text {
        serde_json::Value::String(value.to_string())
    } else {
        serde_json::Value::Number(value.into())
    }
}

impl Cassie {
    /// The next value of `sequence`, or the one that an earlier run of the
    /// statement drew for the same row.
    fn draw_default_value(
        &self,
        session: Option<&CassieSession>,
        sequence: &str,
    ) -> Result<i64, CassieError> {
        use super::vector_write::requests;

        if let Some(value) = requests::redrawn_sequence_value(sequence) {
            if let (Some(session), Some(metadata)) = (session, self.default_sequence(sequence)) {
                session.record_sequence_value(&metadata.name, metadata.object_id, value, true)?;
            }
            return Ok(value);
        }
        let value = self.draw_reserved_value(session, sequence)?;
        let public = self
            .default_sequence(sequence)
            .map_or(Ok(false), |metadata| {
                self.midge
                    .is_private_sequence(&metadata)
                    .map(|private| !private)
            })?;
        // The rows of a run take the values of a private sequence with them.
        if public {
            requests::remember_sequence_value(sequence, value);
        }
        Ok(value)
    }

    /// The sequence that a column default names. The default database stores the
    /// bare name, which a restored copy of the database has as well.
    pub(crate) fn default_sequence(&self, sequence: &str) -> Option<SequenceMeta> {
        let found = self.catalog.get_sequence(sequence)?;
        let canonical = self.midge.canonical_collection_name(sequence);
        if self.midge.canonical_collection_name(&found.name) == canonical {
            return Some(found);
        }
        self.catalog.get_sequence(&canonical)
    }

    /// Moves the stored `sequence` with `advance` and records where it stands
    /// as the value that `session` drew last.
    ///
    /// # Errors
    ///
    /// Returns an error when the sequence cannot advance or be stored.
    pub(crate) fn advance_sequence<T>(
        &self,
        session: Option<&CassieSession>,
        sequence: &str,
        advance: impl Fn(&mut SequenceMeta) -> Result<T, SequenceError>,
    ) -> Result<T, CassieError> {
        if let Some(session) = session {
            session.admit_sequence_projection_effect()?;
        }
        self.midge.with_sequence_update_gate(sequence, || {
            let (drawn, updated) = self.midge.update_sequence_retrying(sequence, |metadata| {
                advance(metadata).map_err(Into::into)
            })?;
            let history = session.map_or(Ok(()), |session| {
                session.record_sequence_value(
                    &updated.name,
                    updated.object_id,
                    updated.current_value,
                    true,
                )
            });
            if !self.midge.is_private_sequence(&updated)? {
                self.publication_catalog.update_sequence_cursor(&updated);
                if let Some(session) = session {
                    session.mirror_published_sequence_cursor(&updated);
                }
            }
            history?;
            Ok::<_, CassieError>(drawn)
        })
    }

    /// `values` of a sequence as a new column `field` stores them.
    ///
    /// # Errors
    ///
    /// Returns an error when the column cannot hold a value.
    pub(crate) fn stored_sequence_values(
        field: &FieldMeta,
        values: Vec<i64>,
    ) -> Result<Vec<serde_json::Value>, CassieError> {
        let as_text = is_character_type(&field.data_type);
        values
            .into_iter()
            .map(|value| Self::stored_field_value(field, &sequence_value(value, as_text)))
            .collect()
    }

    /// The temporal view in which defaults read the clock: the one installed
    /// for the running statement, else the session's, else UTC now.
    pub(crate) fn statement_clock(session: Option<&CassieSession>) -> Arc<TemporalSession> {
        session
            .and_then(CassieSession::statement_execution_controls)
            .and_then(QueryExecutionControls::temporal_session)
            .or_else(|| {
                crate::midge::adapter::PublicationControlScope::current_query_controls()
                    .and_then(|controls| controls.temporal_session())
            })
            .or_else(|| session.and_then(CassieSession::binding_temporal_session))
            .unwrap_or_default()
    }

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
            .or_else(|| self.domain_default_json(collection, field, session)))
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
        let definition = self.write_definition(session, collection);
        let constraints = &definition.constraints;
        if !constraints.is_empty() {
            apply_default_values(self, session, collection, &mut payload, constraints)?;
        }
        if let Some(schema) = &definition.schema {
            self.apply_domain_defaults_in(schema, &mut payload, session)?;
        }
        if let Some(object) = payload.as_object_mut() {
            for field in explicit_json_nulls {
                object.remove(*field);
            }
        }
        // A conflict can be on a generated column, and `EXCLUDED` shows it.
        if constraints
            .iter()
            .any(|constraint| constraint.generated.is_some())
        {
            if let Some(schema) = &definition.schema {
                Self::canonicalize_document(collection, schema, &mut payload)?;
                Self::fill_generated_columns(schema, constraints, &mut payload)?;
            }
        }
        Ok(payload)
    }
}
