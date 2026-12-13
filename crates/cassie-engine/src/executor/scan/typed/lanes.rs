//! Typed scan columns built from storage lanes that need a logical conversion.

use crate::executor::retained_memory::{add, mul};
use crate::executor::typed_batch::Column;
use crate::executor::QueryError;
use crate::runtime::QueryExecutionControls;
use crate::types::lanes::{LaneValidity, RawLanes};
use crate::types::{DataType, Value};

/// A DATE column from its stored text lanes, converted exactly as the
/// document path converts each stored string.
pub(super) fn date_column(
    controls: &QueryExecutionControls,
    data_type: &DataType,
    raw: &RawLanes,
) -> Result<Column, QueryError> {
    let RawLanes::Utf8 {
        bytes,
        offsets,
        validity,
    } = raw
    else {
        return Err(QueryError::General(
            "DATE lane is not stored text".to_owned(),
        ));
    };
    let rows = offsets.len().saturating_sub(1);
    let _memory =
        controls.reserve_query_memory(add(mul(rows, size_of::<Value>())?, bytes.len())?)?;
    let mut values = Vec::with_capacity(rows);
    for lane in 0..rows {
        let valid = match validity {
            LaneValidity::AllValid => true,
            LaneValidity::Flags(flags) => flags.get(lane).copied().unwrap_or(false),
            LaneValidity::Words(words) => words
                .get(lane / 64)
                .is_some_and(|word| word & (1 << (lane % 64)) != 0),
        };
        values.push(if valid {
            let text = &bytes[offsets[lane]..offsets[lane + 1]];
            match (
                data_type,
                crate::types::extended::temporal_date_column_value(text),
            ) {
                (DataType::Date, Some(date)) => Value::Typed(date),
                _ => super::super::try_json_to_typed_value(
                    &serde_json::Value::String(text.to_owned()),
                    data_type,
                )?,
            }
        } else {
            Value::Null
        });
    }
    Column::from_values(controls, data_type, &values)
}
