//! Engine adapters for the typed INSERT payload owned by `cassie-mutations`.
use super::{Cassie, FieldMeta, QueryError};

use cassie_mutations::InsertValue;

pub(super) fn payload(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    table: &str,
    fields: &[FieldMeta],
    row: &[InsertValue],
) -> Result<serde_json::Value, QueryError> {
    cassie_mutations::build_insert_payload(
        fields,
        row,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |field, value, kind| {
            let literal;
            let value = match kind {
                cassie_mutations::InsertValueKind::Typed => value,
                cassie_mutations::InsertValueKind::UnknownLiteral => {
                    literal = super::super::unknown_literal_value(
                        value.clone(),
                        &field.data_type,
                        session,
                    )?;
                    &literal
                }
            };
            super::value_to_json_for_field(&field.name, value, &field.data_type, session)
        },
        |payload, explicit_json_nulls| {
            Ok(cassie.apply_insert_defaults(table, payload, explicit_json_nulls, session)?)
        },
    )
}
