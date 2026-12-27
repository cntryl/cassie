//! Local scratch for a direct integer and text projection ordered by text, then integer.

use super::{
    add, key_header, tie, BatchRow, Cassie, CassieError, DataType, Encoded, Encoding, Expr,
    NullsOrder, OrderExpr, PhysicalPlan, QueryExecutionControls, QueryMemoryReservation,
    SortDirection, TransferAdmission, Value,
};

pub(super) fn eligible(cassie: &Cassie, plan: &PhysicalPlan, first: &str, second: &str) -> bool {
    let [id, payload] = plan.read.projected_scan_fields.as_slice() else {
        return false;
    };
    let [OrderExpr {
        expr: Expr::Column(text),
        ..
    }, OrderExpr {
        expr: Expr::Column(integer),
        ..
    }] = plan.logical.order.as_slice()
    else {
        return false;
    };
    first == id
        && second == payload
        && text == payload
        && integer == id
        && id != payload
        && cassie
            .catalog
            .inspect_collection_schema(&plan.collection, |schema| {
                schema.field(id).is_some_and(|field| {
                    field.domain.is_none()
                        && matches!(field.data_type, DataType::Int | DataType::BigInt)
                }) && schema.field(payload).is_some_and(|field| {
                    field.domain.is_none() && field.data_type == DataType::Text
                })
            })
            == Some(true)
}

pub(super) fn encode(
    wire: &Encoding<'_>,
    row: &BatchRow,
    controls: &QueryExecutionControls,
    transfer: &QueryMemoryReservation,
) -> Result<Encoded, CassieError> {
    let [(identity, _), (id_name, id), (payload_name, payload)] = row.entries() else {
        return Err(CassieError::Execution(
            "unexpected two-key scratch row".into(),
        ));
    };
    if identity != crate::types::row_identity::ROW_IDENTITY_COLUMN
        || [id_name, payload_name].into_iter().ne(wire.fields)
    {
        return Err(CassieError::Execution(
            "unexpected two-key scratch fields".into(),
        ));
    }
    let id = match id {
        Value::Int64(value) => Some(*value),
        Value::Null => None,
        _ => return Err(CassieError::Execution("invalid integer scratch key".into())),
    };
    let payload = match payload {
        Value::String(value) => Some(value.as_str()),
        Value::Null => None,
        _ => return Err(CassieError::Execution("invalid text scratch key".into())),
    };
    let text = payload.unwrap_or_default();
    wire.check_frame(id.unwrap_or_default(), text)?;
    let (tie, _tie_memory) = tie::serialize(row, controls)
        .map_err(CassieError::from)?
        .into_parts();
    let zeros = text.as_bytes().iter().filter(|byte| **byte == 0).count();
    let text_key_bytes = add(3, add(text.len(), zeros)?)?;
    let key_bytes = add(add(text_key_bytes, 9)?, tie.len())?;
    let bytes = add(key_bytes, add(9, text.len())?)?;
    let admission = TransferAdmission::reserve(bytes, transfer, wire.connection)?;
    let mut buffer = admission.allocate()?;
    let order = &wire.order[0];
    let descending = matches!(order.direction, SortDirection::Desc);
    let nulls_first = order
        .nulls
        .map_or(descending, |nulls| matches!(nulls, NullsOrder::First));
    buffer.push(u8::from(payload.is_none() != nulls_first));
    // A zero byte sorts after the terminator and before any nonzero byte.
    // Complement only the text component on DESC, leaving NULL order independent.
    for byte in text.bytes() {
        buffer.push(byte);
        if byte == 0 {
            buffer.push(1);
        }
    }
    buffer.extend_from_slice(&[0, 0]);
    if descending {
        for byte in &mut buffer[1..] {
            *byte = !*byte;
        }
    }
    buffer.extend_from_slice(&key_header(id, &wire.order[1]));
    buffer.extend_from_slice(tie.as_bytes());
    buffer.push(u8::from(id.is_none()) | (u8::from(payload.is_none()) << 1));
    buffer.extend_from_slice(&id.unwrap_or_default().to_be_bytes());
    buffer.extend_from_slice(text.as_bytes());
    Ok(Encoded {
        bytes: buffer,
        key_bytes,
        _admission: admission,
    })
}
