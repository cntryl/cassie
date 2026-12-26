//! The column default across `ALTER COLUMN ... TYPE`.
//!
//! As in PostgreSQL, a default is converted by an assignment cast from the old
//! type, never by the `USING` expression, and the change is refused with
//! `42804` when there is no such cast.

use super::Context;
use crate::catalog::{
    volatile_default_accepts, FieldConstraint, SequenceOptions, SequenceParameters,
};
use crate::executor::batch::BatchRow;
use crate::executor::execution::dml::value_to_json_for_field;
use crate::executor::{scan, QueryError};
use crate::sql::binder::assignment_casts::{assignable, family, Family};
use crate::sql::binder::{assigned_column, assigned_default};
use crate::types::DataType;
use cassie_catalog::CollectionSchema;
use cassie_runtime::{CassieError, DiagnosticError};

/// What the type change does to the column default. It is worked out, and can
/// be refused, before anything is written.
#[derive(Default)]
pub(super) struct DefaultChange {
    literal: Option<serde_json::Value>,
    /// The text of `written` depends on the time zone of the session that
    /// inserts a row, so each insert computes it.
    is_computed: bool,
    /// The default as it was first written. The next type change starts from
    /// it again, so that no conversion in between loses a part of it.
    written: Option<String>,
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
        let schema = self.cassie.catalog.get_schema(table);
        let source = schema.as_ref().and_then(|schema| {
            let meta = schema.fields.iter().find(|meta| meta.name == field)?;
            Some((schema, &meta.data_type))
        });
        let constraint = self
            .cassie
            .catalog
            .get_constraints(table)
            .into_iter()
            .find(|constraint| constraint.field == field);
        let (Some((schema, source)), Some(constraint)) = (source, constraint) else {
            return Ok(unchanged);
        };
        if source == data_type {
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
        let computed = constraint.default_expression.as_ref().filter(|written| {
            constraint.default_value.is_none()
                && crate::catalog::parse_volatile_default_expression(written).is_none()
        });
        if let Some(written) = computed {
            let (own, literal) = self
                .folded(field, schema, data_type, written)?
                .ok_or_else(|| refused(field, data_type))?;
            return if is_zoned(&own, data_type) {
                Ok(unchanged)
            } else {
                Ok(DefaultChange {
                    literal: Some(literal),
                    written: Some(written.clone()),
                    ..unchanged
                })
            };
        }
        match (&constraint.default_value, &constraint.default_expression) {
            (Some(value), expression) if !value.is_null() => {
                let written = expression.clone().or_else(|| written(value, source));
                let folded = written
                    .as_deref()
                    .map(|written| self.folded(field, schema, data_type, written))
                    .transpose()
                    .map(Option::flatten)
                    .map_err(CassieError::from);
                let mut is_computed = false;
                let literal = match folded {
                    Ok(Some((own, literal))) => {
                        is_computed = is_zoned(&own, data_type);
                        literal
                    }
                    Ok(None) if assignable(source, data_type) => {
                        self.converted(field, schema, data_type, value)?
                    }
                    Ok(None) => return Err(refused(field, data_type)),
                    // The rows that take the default are refused, not the change.
                    Err(error) if error.sql_state().starts_with("22") => value.clone(),
                    Err(error) => return Err(error.into()),
                };
                Ok(DefaultChange {
                    literal: (!is_computed).then_some(literal),
                    written,
                    is_computed,
                    ..unchanged
                })
            }
            (None, Some(expression)) if !volatile_survives(expression, data_type) => {
                Err(refused(field, data_type))
            }
            _ => Ok(unchanged),
        }
    }

    /// The own type of the default `written`, and its value in a column of the
    /// type `target`. `None` when its own type is not known.
    fn folded(
        &self,
        field: &str,
        schema: &CollectionSchema,
        target: &DataType,
        written: &str,
    ) -> Result<Option<(DataType, serde_json::Value)>, QueryError> {
        let context = self.cassie.binding_context_for_session(self.session);
        let catalog = &self.cassie.catalog;
        let Some((source, expression)) =
            assigned_default(field, target, written, schema, catalog, &context)?
        else {
            return Ok(None);
        };
        if !assignable(&source, target) {
            return Err(refused(field, target));
        }
        let (value, _memory) = self.evaluated(&expression, &BatchRow::new(Vec::new()))?;
        let session = self.session;
        value_to_json_for_field(field, &value, target, session).map(|value| Some((source, value)))
    }

    /// Converts the literal default through the same assignment cast used for
    /// an ordinary value of the old column, retaining the target spelling.
    fn converted(
        &self,
        field: &str,
        schema: &CollectionSchema,
        target: &DataType,
        default: &serde_json::Value,
    ) -> Result<serde_json::Value, QueryError> {
        let context = self.cassie.binding_context_for_session(self.session);
        let expression = assigned_column(field, target, schema, &self.cassie.catalog, &context)?;
        let mut values = serde_json::Map::new();
        values.insert(field.to_owned(), default.clone());
        let row = scan::RowTemplate::for_using(schema).row("", &serde_json::Value::Object(values));
        let row = scan::hydrate_character_arrays(row, self.controls)?;
        let (value, _memory) = self.evaluated(&expression, &row)?;
        value_to_json_for_field(field, &value, target, self.session)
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
        if change.literal.is_some() || change.is_computed {
            let (value, written) = (change.literal, change.written);
            crate::executor::execution::sequence_command::mutate_field_constraint(
                self.cassie,
                table,
                field,
                |constraint: &mut FieldConstraint| {
                    constraint.default_value = value;
                    constraint.default_expression = written;
                },
            )?;
        }
        Ok(())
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

/// Whether the text of a `source` value in a `target` column depends on the
/// time zone of the session.
fn is_zoned(source: &DataType, target: &DataType) -> bool {
    matches!(
        target.flattened(),
        DataType::Text | DataType::Varchar { .. } | DataType::Char { .. } | DataType::Name
    ) && matches!(family(source.flattened()), Some(Family::TimestampTz))
}

/// The stored default `value` of a `source` column as SQL with its type.
fn written(value: &serde_json::Value, source: &DataType) -> Option<String> {
    let quoted = |text: &str| {
        Some(format!(
            "'{}'::{}",
            text.replace('\'', "''"),
            source.type_name()
        ))
    };
    match value {
        document if source.is_json() => quoted(&document.to_string()),
        serde_json::Value::String(text) => quoted(text),
        // A bare number with a decimal point would be a numeric.
        serde_json::Value::Number(number) if number.is_f64() => quoted(&number.to_string()),
        serde_json::Value::Number(_) | serde_json::Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

fn diagnostic(sql_state: &'static str, message: String) -> QueryError {
    QueryError::Cassie(CassieError::from(DiagnosticError::new(sql_state, message)))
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
