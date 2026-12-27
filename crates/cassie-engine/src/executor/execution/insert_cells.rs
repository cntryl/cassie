//! Engine adapters for the typed INSERT payload owned by `cassie-mutations`.
use super::{Cassie, FieldMeta, QueryError};

use cassie_mutations::InsertValue;

use crate::app::sequence_blocks::SequenceBlocks;

/// Lets the statement reserve sequence values for its rows together. A row
/// with `DEFAULT` for one column may give a value for another, so the number
/// of values is not known then.
pub(super) fn reserve_sequence_values(rows: &[Vec<InsertValue>]) -> Option<SequenceBlocks> {
    let known = !rows
        .iter()
        .flatten()
        .any(|cell| matches!(cell, InsertValue::Default));
    SequenceBlocks::start(if known { rows.len() } else { 1 })
}

/// The payload of each row, with its defaults drawn when it is read.
pub(super) fn payloads<'a>(
    cassie: &'a Cassie,
    session: Option<&'a crate::app::CassieSession>,
    table: &'a str,
    fields: &'a [FieldMeta],
    rows: Vec<Vec<InsertValue>>,
) -> impl Iterator<Item = Result<serde_json::Value, QueryError>> + 'a {
    let count = rows.len();
    rows.into_iter().enumerate().map(move |(index, row)| {
        SequenceBlocks::rows_left(count - index);
        payload(cassie, session, table, fields, &row)
    })
}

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
