//! Admission for reached casts that can expand a compact scalar input.
use super::{DataType, EvalContext, QueryError, ScalarValue, Value};
use crate::types::{extended::numeric, typed::TypedValue};
use cassie_runtime::memory::retained::{add, mul, numeric_input_bytes, value_clone_bytes};

pub(super) fn target(
    target: &DataType,
    source: Option<&DataType>,
    context: EvalContext<'_>,
) -> Result<(), QueryError> {
    if let (Some(memory), Some(width)) = (
        context.memory,
        super::casts::character_width(target, source),
    ) {
        // Two UTF-8 buffers: the cast result and ScalarValue -> Value copy.
        memory.grow(mul(
            usize::try_from(width)
                .map_err(|_| QueryError::General("CHAR width overflow".into()))?,
            8,
        )?)?;
    }
    Ok(())
}

pub(super) fn value(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    context: EvalContext<'_>,
) -> Result<(), QueryError> {
    let Some(memory) = context.memory else {
        return Ok(());
    };
    let bytes = if *target == DataType::Jsonb || source == Some(&DataType::Jsonb) {
        match value {
            ScalarValue::Str(text) | ScalarValue::Json(text) => {
                crate::types::jsonb::input_text_len(text)
                    .map_err(cassie_runtime::CassieError::TypeInput)?
            }
            _ => 0,
        }
    } else if matches!(
        target,
        DataType::Extended(crate::types::extended::ExtendedType::Numeric(_))
    ) {
        match value {
            ScalarValue::Str(text) => numeric_input_bytes(text)?,
            _ => 0,
        }
    } else {
        0
    };
    // Parser trees plus canonical output and evaluator/result copies remain
    // owned until the enclosing expression (including native matching) ends.
    memory.grow(mul(bytes, 8)?)
}

pub(super) fn value_workspace_bytes(value: &Value) -> Result<usize, QueryError> {
    let bytes = value_clone_bytes(value)?;
    let formatted = match value {
        Value::Json(document) => cassie_runtime::memory::retained::serialized_json_bytes(document)?,
        Value::Typed(TypedValue::Numeric(numeric::Numeric::Finite { mantissa, scale })) => {
            // Binary bit count bounds decimal digits; display-scale padding is
            // independent of the retained coefficient's allocation.
            add(
                usize::try_from(mantissa.bits())
                    .map_err(|_| QueryError::General("numeric size overflow".into()))?,
                *scale as usize + 3,
            )?
        }
        Value::Typed(TypedValue::Bit(bits) | TypedValue::VarBit(bits)) => bits.len(),
        Value::Array(array) => array
            .elements()
            .iter()
            .try_fold(0, |total, value| add(total, value_workspace_bytes(value)?))?,
        _ => 0,
    };
    Ok(add(bytes, formatted)?)
}
