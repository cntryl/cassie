//! Local scratch for a direct integer and text projection ordered by both fields.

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
        expr: Expr::Column(leading),
        ..
    }, OrderExpr {
        expr: Expr::Column(trailing),
        ..
    }] = plan.logical.order.as_slice()
    else {
        return false;
    };
    first == id
        && second == payload
        && ((leading == payload && trailing == id)
            || (leading == id && trailing == payload))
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
    wire.check_frame(id, text)?;
    let (tie, _tie_memory) = tie::serialize(row, controls)
        .map_err(CassieError::from)?
        .into_parts();
    let mut zeros = 0;
    for chunk in text.as_bytes().chunks(1024) {
        controls.check_interruption()?;
        zeros += chunk.iter().filter(|&&byte| byte == 0).count();
    }
    let text_key_bytes = add(3, add(text.len(), zeros)?)?;
    let key_bytes = add(add(text_key_bytes, 9)?, tie.len())?;
    let bytes = add(key_bytes, add(9, text.len())?)?;
    let admission = TransferAdmission::reserve(bytes, transfer, wire.connection)?;
    let mut buffer = admission.allocate()?;
    for order in wire.order {
        if matches!(&order.expr, Expr::Column(name) if name.as_str() == id_name.as_str()) {
            buffer.extend_from_slice(&key_header(id, order));
        } else {
            append_text_key(&mut buffer, payload, order, controls)?;
        }
    }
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

fn append_text_key(
    buffer: &mut Vec<u8>,
    payload: Option<&str>,
    order: &OrderExpr,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let descending = matches!(order.direction, SortDirection::Desc);
    let nulls_first = order
        .nulls
        .map_or(descending, |nulls| matches!(nulls, NullsOrder::First));
    buffer.push(u8::from(payload.is_none() != nulls_first));
    // The null rank and tie are independent of the direction. Escape zero
    // so the terminator sorts before every extension of the same prefix.
    let mask = if descending { u8::MAX } else { 0 };
    for chunk in payload.unwrap_or_default().as_bytes().chunks(1024) {
        controls.check_interruption()?;
        for &byte in chunk {
            buffer.push(byte ^ mask);
            if byte == 0 {
                buffer.push(1 ^ mask);
            }
        }
    }
    buffer.extend_from_slice(&[mask, mask]);
    Ok(())
}
