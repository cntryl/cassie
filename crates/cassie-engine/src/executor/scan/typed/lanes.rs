//! Typed scan columns built from storage lanes that need a logical conversion.

use crate::executor::typed_batch::{check_lane_controls, Column};
use crate::executor::QueryError;
use crate::types::lanes::{LaneValidity, RawLanes};
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};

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
    // Each distinct text converts once. A column of repeated dates then reads
    // as a dictionary of the converted values, which also keeps the generic
    // dictionary search, capped at 64 entries, off this path.
    let mut codes = Vec::with_capacity(rows);
    let mut flags = Vec::with_capacity(rows);
    let mut codes_by_text =
        std::collections::HashMap::<&str, usize, foldhash::fast::RandomState>::default();
    let mut entries = Vec::<Value>::new();
    for lane in 0..rows {
        check_lane_controls(controls, lane)?;
        let valid = match validity {
            LaneValidity::AllValid => true,
            LaneValidity::Flags(flags) => flags.get(lane).copied().unwrap_or(false),
            LaneValidity::Words(words) => words
                .get(lane / 64)
                .is_some_and(|word| word & (1 << (lane % 64)) != 0),
        };
        flags.push(valid);
        if !valid {
            codes.push(0);
            continue;
        }
        let text = &bytes[offsets[lane]..offsets[lane + 1]];
        let code = if let Some(code) = codes_by_text.get(text) {
            *code
        } else {
            let value = match (
                data_type,
                crate::types::extended::temporal_date_column_value(text),
            ) {
                (DataType::Date, Some(date)) => Value::Typed(date),
                _ => super::super::try_json_to_typed_value(
                    &serde_json::Value::String(text.to_owned()),
                    data_type,
                )?,
            };
            entries.push(value);
            codes_by_text.insert(text, entries.len() - 1);
            entries.len() - 1
        };
        codes.push(code);
    }
    if entries.is_empty() || entries.len() > rows / 2 {
        // Nothing repeats enough for a dictionary to pay.
        let values = (0..rows)
            .map(|lane| {
                if flags[lane] {
                    entries[codes[lane]].clone()
                } else {
                    Value::Null
                }
            })
            .collect::<Vec<_>>();
        return Column::from_values(controls, data_type, &values);
    }
    Column::from_distinct_values(controls, data_type, &entries)?
        .dictionary(controls, &codes, &flags)
}
