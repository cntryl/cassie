//! The column default across `ALTER COLUMN ... TYPE`.
//!
//! As in PostgreSQL, a default is converted by an assignment cast from the old
//! type, never by the `USING` expression, and the change is refused with
//! `42804` when there is no such cast.

use super::Context;
use crate::app::Cassie;
use crate::catalog::{
    volatile_default_accepts, FieldConstraint, SequenceOptions, SequenceParameters,
};
use crate::executor::filter::{cast_value_in, temporal::session_of};
use crate::executor::QueryError;
use crate::sql::binder::assignment_casts::{
    assignable, character_array, family, timestamp_array, without_lengths, Family,
};
use crate::types::{array_value::format_text_in, DataType, Value};
use cassie_runtime::{CassieError, DiagnosticError};

/// What the type change does to the column default. It is worked out, and can
/// be refused, before anything is written.
#[derive(Default)]
pub(super) struct DefaultChange {
    literal: Option<serde_json::Value>,
    identity_sequence: Option<(String, SequenceParameters)>,
}

impl Context<'_> {
    pub(super) fn default_change(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
    ) -> Result<DefaultChange, QueryError> {
        let unchanged = DefaultChange::default();
        let source = self
            .cassie
            .catalog
            .get_schema(table)
            .and_then(|schema| schema.fields.into_iter().find(|meta| meta.name == field))
            .map(|meta| meta.data_type);
        let constraint = self
            .cassie
            .catalog
            .get_constraints(table)
            .into_iter()
            .find(|constraint| constraint.field == field);
        let (Some(source), Some(constraint)) = (source, constraint) else {
            return Ok(unchanged);
        };
        if source == *data_type {
            return Ok(unchanged);
        }
        if let Some(sequence) = constraint.default_sequence.as_deref() {
            if constraint.identity.is_some() {
                let identity_sequence = self.retyped_sequence(sequence, data_type)?;
                return Ok(DefaultChange {
                    identity_sequence: Some((sequence.to_owned(), identity_sequence)),
                    ..unchanged
                });
            }
            // `nextval` yields a bigint.
            return if assignable(&DataType::BigInt, data_type) {
                Ok(unchanged)
            } else {
                Err(refused(field, data_type))
            };
        }
        match (&constraint.default_value, &constraint.default_expression) {
            (Some(value), _) if !value.is_null() => {
                if !assignable(&source, data_type) {
                    return Err(refused(field, data_type));
                }
                Ok(DefaultChange {
                    literal: Some(self.converted(field, &source, data_type, value)?),
                    ..unchanged
                })
            }
            (None, Some(expression)) if !volatile_survives(expression, data_type) => {
                Err(refused(field, data_type))
            }
            _ => Ok(unchanged),
        }
    }

    pub(super) fn publish_default(
        &self,
        table: &str,
        field: &str,
        change: DefaultChange,
    ) -> Result<(), QueryError> {
        if let Some((sequence, parameters)) = change.identity_sequence {
            let ((), updated) = self
                .cassie
                .midge
                .update_sequence(&sequence, |metadata| {
                    let cursor = metadata.cursor();
                    metadata.set_parameters(parameters);
                    metadata.set_cursor(cursor);
                    Ok(())
                })
                .map_err(QueryError::from)?;
            self.cassie.catalog.register_sequence(updated);
        }
        if let Some(value) = change.literal {
            crate::executor::execution::sequence_command::mutate_field_constraint(
                self.cassie,
                table,
                field,
                |constraint: &mut FieldConstraint| {
                    constraint.default_value = Some(value);
                    constraint.default_expression = None;
                },
            )?;
        }
        Ok(())
    }

    /// The literal `default` of a `source` column as a `target` column stores it.
    fn converted(
        &self,
        field: &str,
        source: &DataType,
        target: &DataType,
        default: &serde_json::Value,
    ) -> Result<serde_json::Value, QueryError> {
        let value = match source {
            DataType::Json | DataType::Jsonb if target.is_json() => return Ok(default.clone()),
            DataType::Json => Value::String(default.to_string()),
            DataType::Jsonb => {
                Value::String(crate::types::jsonb::format(default).map_err(CassieError::TypeInput)?)
            }
            _ => crate::executor::scan::try_json_to_typed_value(default, source)?,
        };
        // A timestamp array holds the text a column stores, which names UTC.
        let value = match value {
            Value::Array(array) if timestamp_array(source) => {
                let session = session_of(Some(self.controls));
                format_text_in(&array, &DataType::Timestamp, &session)
                    .map_or(Value::Array(array), Value::String)
            }
            value => value,
        };
        let value = match target {
            // The check below refuses a long value; a cast to the length would
            // cut it off.
            DataType::Json | DataType::Jsonb | DataType::Vector(_) => value,
            _ if character_array(target) => cast_value_in(&value, target, Some(self.controls))?,
            _ => cast_value_in(&value, &without_lengths(target), Some(self.controls))?,
        };
        let stored = match value {
            Value::Array(array) => array.to_storage_json(),
            value => crate::executor::execution::dml::value_to_json_for_field(
                field,
                &value,
                target,
                self.session,
            )?,
        };
        Cassie::validate_value_against_data_type(field, target, &stored)?;
        Ok(stored)
    }

    /// An identity sequence has the type of its column. Limits that were not
    /// declared move to the limits of the new type.
    fn retyped_sequence(
        &self,
        sequence: &str,
        data_type: &DataType,
    ) -> Result<SequenceParameters, QueryError> {
        if !matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ) {
            return Err(diagnostic(
                "22023",
                "identity column type must be smallint, integer, or bigint".to_string(),
            ));
        }
        let current = self
            .cassie
            .catalog
            .get_sequence(sequence)
            .ok_or_else(|| QueryError::General(format!("sequence '{sequence}' does not exist")))?
            .parameters();
        let increment = Some(current.increment);
        let undeclared = SequenceParameters::resolve(
            None,
            &SequenceOptions {
                increment,
                ..SequenceOptions::default()
            },
            &current.data_type,
        )
        .map_err(CassieError::from)?;
        let options = SequenceOptions {
            data_type: Some(data_type.clone()),
            min_value: (current.min_value != undeclared.min_value)
                .then_some(Some(current.min_value)),
            max_value: (current.max_value != undeclared.max_value)
                .then_some(Some(current.max_value)),
            ..SequenceOptions::default()
        };
        SequenceParameters::resolve(Some(&current), &options, &current.data_type)
            .map_err(|error| QueryError::Cassie(error.into()))
    }
}

fn diagnostic(sql_state: &'static str, message: String) -> QueryError {
    QueryError::Cassie(DiagnosticError::new(sql_state, message).into())
}

fn refused(field: &str, data_type: &DataType) -> QueryError {
    diagnostic(
        "42804",
        format!(
            "default for column \"{field}\" cannot be cast automatically to type {}",
            data_type.type_name()
        ),
    )
}

/// Whether a `target` column can still evaluate the volatile default
/// `expression`. Every character column stores its text, and a date or
/// timestamp column reads either clock.
fn volatile_survives(expression: &str, target: &DataType) -> bool {
    let target = target.flattened();
    volatile_default_accepts(expression, target)
        || (matches!(target, DataType::Name | DataType::Char { .. })
            && volatile_default_accepts(expression, &DataType::Text))
        || (matches!(
            family(target),
            Some(Family::Date | Family::Timestamp | Family::TimestampTz)
        ) && (volatile_default_accepts(expression, &DataType::Date)
            || volatile_default_accepts(expression, &DataType::Timestamp)))
}
