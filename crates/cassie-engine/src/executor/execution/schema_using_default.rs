//! The column default across `ALTER COLUMN ... TYPE`.
//!
//! As in PostgreSQL, a default is converted by an assignment cast from the old
//! type, never by the `USING` expression, and the change is refused with
//! `42804` when there is no such cast.

use std::mem::discriminant;

use super::Context;
use crate::app::Cassie;
use crate::catalog::{
    volatile_default_accepts, FieldConstraint, SequenceOptions, SequenceParameters,
};
use crate::executor::filter::cast_value_in;
use crate::executor::QueryError;
use crate::types::extended::ExtendedType;
use crate::types::{DataType, Value};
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
        let value = match target {
            // The assignment below checks the length; a cast would truncate.
            DataType::Text | DataType::Char { .. } | DataType::Varchar { .. } => {
                cast_value_in(&value, &DataType::Text, Some(self.controls))?
            }
            DataType::Json | DataType::Jsonb | DataType::Vector(_) => value,
            _ => cast_value_in(&value, target, Some(self.controls))?,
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

/// The types between which PostgreSQL casts on assignment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Integer,
    Numeric,
    ObjectId,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    Interval,
    Json,
    Bits,
    Network,
    MacAddress,
}

fn family(data_type: &DataType) -> Option<Family> {
    Some(match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => Family::Integer,
        DataType::Float | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_)) => {
            Family::Numeric
        }
        DataType::ObjectId(_) => Family::ObjectId,
        DataType::Date | DataType::Extended(ExtendedType::Date) => Family::Date,
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => Family::Time,
        DataType::Extended(ExtendedType::TimeTz { .. }) => Family::TimeTz,
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
            Family::Timestamp
        }
        DataType::Extended(ExtendedType::TimestampTz { .. }) => Family::TimestampTz,
        DataType::Extended(ExtendedType::Interval { .. }) => Family::Interval,
        DataType::Json | DataType::Jsonb => Family::Json,
        DataType::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }) => Family::Bits,
        DataType::Extended(ExtendedType::Inet | ExtendedType::Cidr) => Family::Network,
        DataType::Extended(ExtendedType::Macaddr | ExtendedType::Macaddr8) => Family::MacAddress,
        _ => return None,
    })
}

/// Whether a `source` value can be assigned to a `target` column without an
/// explicit cast. Anything can be assigned to a character column.
fn assignable(source: &DataType, target: &DataType) -> bool {
    let (source, target) = (source.flattened(), target.flattened());
    if source == target
        || matches!(
            target,
            DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
        )
    {
        return true;
    }
    if let (DataType::Array(source), DataType::Array(target)) = (source, target) {
        return assignable(source, target);
    }
    match (family(source), family(target)) {
        (Some(source), Some(target)) => {
            source == target
                || matches!(
                    (source, target),
                    (Family::Integer, Family::Numeric | Family::ObjectId)
                        | (Family::Numeric | Family::ObjectId, Family::Integer)
                        | (Family::Date, Family::Timestamp | Family::TimestampTz)
                        | (
                            Family::Timestamp,
                            Family::Date | Family::Time | Family::TimestampTz
                        )
                        | (
                            Family::TimestampTz,
                            Family::Date | Family::Time | Family::TimeTz | Family::Timestamp
                        )
                        | (Family::Time, Family::TimeTz | Family::Interval)
                        | (Family::TimeTz | Family::Interval, Family::Time)
                )
        }
        (None, None) => discriminant(source) == discriminant(target),
        _ => false,
    }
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
