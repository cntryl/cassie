//! Primitive physical key carriers inferred without altering SQL row descriptors.
use std::mem::size_of;

use super::{check_controls, check_lane_controls, relational::native_type, QueryError, TypedBatch};
use crate::executor::batch::BatchRow;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};

/// Whether every value of `columns` is NULL or one native scalar per column.
pub(crate) fn native_columns(
    controls: &QueryExecutionControls,
    rows: &[BatchRow],
    columns: &[usize],
) -> Result<bool, QueryError> {
    for column in columns {
        if infer_column(controls, rows, *column)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn from_rows(
    controls: &QueryExecutionControls,
    rows: &[BatchRow],
    columns: &[usize],
) -> Result<Option<TypedBatch>, QueryError> {
    check_controls(controls)?;
    if controls.uses_relational_cte_boundary() {
        return Ok(None);
    }
    // Complete eligibility without allocating or consuming input. Mixed physical variants decline
    // rather than coercing exact integers through FLOAT; each set branch infers independently.
    for column in columns {
        if infer_column(controls, rows, *column)?.is_none() {
            return Ok(None);
        }
    }
    let inline = add(size_of::<Vec<Value>>(), size_of::<(ColumnName, DataType)>())?;
    let bytes = mul(
        columns.len(),
        add(inline, mul(rows.len(), size_of::<Value>())?)?,
    )?;
    let _scratch = controls.reserve_query_memory(bytes)?;
    let mut schema = Vec::with_capacity(columns.len());
    let mut values = Vec::with_capacity(columns.len());
    for column in columns {
        let data_type = infer_column(controls, rows, *column)?
            .expect("eligibility was established without modifying input");
        schema.push((ColumnName::from(""), data_type));
        let mut cells = Vec::with_capacity(rows.len());
        for (lane, row) in rows.iter().enumerate() {
            check_lane_controls(controls, lane)?;
            cells.push(row.entries()[*column].1.clone());
        }
        values.push(cells);
    }
    TypedBatch::from_columns(controls, &schema, &values, rows.len(), None).map(Some)
}

fn infer_column(
    controls: &QueryExecutionControls,
    rows: &[BatchRow],
    column: usize,
) -> Result<Option<DataType>, QueryError> {
    let mut inferred = DataType::Null;
    let mut declared = None;
    for (lane, row) in rows.iter().enumerate() {
        check_lane_controls(controls, lane)?;
        let Some((_, value)) = row.entries().get(column) else {
            return Ok(None);
        };
        if let Some(data_type) = row.data_types().get(column) {
            if !native_type(data_type)
                || declared
                    .as_ref()
                    .is_some_and(|previous| previous != data_type)
            {
                return Ok(None);
            }
            declared = Some(data_type.clone());
        }
        let carrier = match value {
            Value::Null => continue,
            Value::Int64(_) => DataType::BigInt,
            Value::Float64(_) => DataType::Float,
            Value::Bool(_) => DataType::Boolean,
            Value::String(_)
            | Value::Vector(_)
            | Value::Json(_)
            | Value::Array(_)
            | Value::Typed(_) => return Ok(None),
        };
        if inferred != DataType::Null && inferred != carrier {
            return Ok(None);
        }
        inferred = carrier;
    }
    if let Some(declared) = declared {
        let compatible = inferred == DataType::Null
            || match (&declared, &inferred) {
                (DataType::SmallInt | DataType::Int | DataType::BigInt, DataType::BigInt) => true,
                _ => declared == inferred,
            };
        return Ok(compatible.then_some(declared));
    }
    Ok(Some(inferred))
}
