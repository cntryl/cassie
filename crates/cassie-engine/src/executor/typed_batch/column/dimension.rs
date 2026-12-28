//! A star dimension already has validated carriers. Borrow the selected
//! cells until the final column or its dictionary entries are admitted.
use super::{Cell, Column, ColumnData, DictionaryEntry, Storage};
use crate::executor::typed_batch::{
    check_cancellation, check_lane_controls, invalid, owner_bytes, QueryError,
};
use crate::types::{DataType, Value};
use cassie_executor::validity::Validity;
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_runtime::CassieError;
use std::mem::size_of;
use std::sync::Arc;

impl Cell<'_> {
    /// Constants and scalar storage expose the same integer and text values
    /// through a different carrier. Keep DATE in its logical scalar form.
    pub(in crate::executor::typed_batch) fn dimension_carrier(self, data_type: &DataType) -> Self {
        match self {
            Self::Scalar(Value::Null) => Self::Null,
            Self::Scalar(Value::Int64(value)) if *data_type != DataType::Date => {
                Self::Integer(*value)
            }
            Self::Scalar(Value::String(value)) if *data_type == DataType::Text => Self::Text(value),
            _ => self,
        }
    }
}

impl DictionaryEntry for Cell<'_> {
    fn can_code(&self) -> bool {
        !matches!(self, Self::Scalar(value) if !value.can_code())
    }

    fn same(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Null, Self::Null) => true,
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Scalar(a), Self::Scalar(b)) => a.same(b),
            _ => false,
        }
    }

    fn valid(&self) -> bool {
        !matches!(self, Self::Null)
    }

    fn heap_bytes(&self) -> Result<usize, CassieError> {
        match self {
            Self::Text(text) => Ok(text.len()),
            Self::Scalar(value) => value.heap_bytes(),
            _ => Ok(0),
        }
    }

    fn owned(&self) -> Value {
        (*self).to_owned()
    }
}

struct Shape {
    constant: bool,
    sequence: Option<(i64, i64)>,
    can_code: bool,
    mixed: bool,
    heap: usize,
}

impl Shape {
    fn inspect(controls: &QueryExecutionControls, cells: &[Cell<'_>]) -> Result<Self, QueryError> {
        let sequence = match cells {
            [Cell::Integer(start), Cell::Integer(second), ..] => {
                second.checked_sub(*start).map(|step| (*start, step))
            }
            _ => None,
        };
        let mut shape = Self {
            constant: !cells.is_empty(),
            sequence,
            can_code: true,
            mixed: false,
            heap: 0,
        };
        for (lane, cell) in cells.iter().enumerate() {
            check_lane_controls(controls, lane)?;
            shape.constant = shape.constant && cells[0].same(cell);
            shape.sequence = shape.sequence.filter(|&(start, step)| {
                let Ok(lane) = i128::try_from(lane) else {
                    return false;
                };
                matches!(cell, Cell::Integer(value)
                    if i128::from(*value) == i128::from(start) + i128::from(step) * lane)
            });
            shape.can_code &= cell.can_code();
            shape.mixed |= !cell.valid();
            shape.heap = add(shape.heap, cell.heap_bytes()?)?;
        }
        Ok(shape)
    }
}

fn storage(
    controls: &QueryExecutionControls,
    data_type: &DataType,
    cells: &[Cell<'_>],
    shape: &Shape,
) -> Result<(Storage, Validity), QueryError> {
    let mut storage = match data_type {
        DataType::Text => {
            let mut offsets = Vec::with_capacity(cells.len() + 1);
            offsets.push(0);
            Storage::Utf8 {
                bytes: String::with_capacity(shape.heap),
                offsets,
            }
        }
        DataType::Date => Storage::Scalar(Vec::with_capacity(cells.len())),
        _ => Storage::Integer(Vec::with_capacity(cells.len())),
    };
    let mut validity = if shape.mixed {
        Validity::Bitmap(vec![0; cells.len().div_ceil(64)])
    } else {
        Validity::AllValid
    };
    for (lane, cell) in cells.iter().enumerate() {
        check_lane_controls(controls, lane)?;
        if let Validity::Bitmap(words) = &mut validity {
            if cell.valid() {
                words[lane / 64] |= 1_u64 << (lane % 64);
            }
        }
        match (&mut storage, cell) {
            (Storage::Integer(values), Cell::Integer(value)) => values.push(*value),
            (Storage::Integer(values), Cell::Null) => values.push(0),
            (Storage::Utf8 { bytes, offsets }, Cell::Text(text)) => {
                bytes.push_str(text);
                offsets.push(bytes.len());
            }
            (Storage::Utf8 { bytes, offsets }, Cell::Null) => offsets.push(bytes.len()),
            (Storage::Scalar(values), _) => values.push(cell.owned()),
            _ => return Err(invalid("dimension cell does not match its column")),
        }
    }
    Ok((storage, validity))
}

impl Column {
    pub(in crate::executor::typed_batch) fn from_dimension_cells(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        cells: &[Cell<'_>],
    ) -> Result<Self, QueryError> {
        let domain = cells.len();
        let shape = Shape::inspect(controls, cells)?;
        if shape.constant {
            let _memory = controls.reserve_query_memory(cells[0].heap_bytes()?)?;
            return Self::constant(controls, data_type, &cells[0].owned(), domain);
        }
        if let Some((start, step)) = shape.sequence {
            return Self::sequence(controls, data_type, start, step, domain);
        }
        if shape.can_code {
            if let Some(dictionary) = Self::dictionary_values(controls, data_type, cells)? {
                return Ok(dictionary);
            }
        }
        let bitmap = if shape.mixed {
            mul(domain.div_ceil(64), size_of::<u64>())?
        } else {
            0
        };
        let payload = match data_type {
            DataType::Text => mul(add(domain, 1)?, size_of::<usize>())?,
            DataType::Date => mul(domain, size_of::<Value>())?,
            _ => mul(domain, size_of::<i64>())?,
        };
        let bytes = owner_bytes::<ColumnData>(add(
            add(add(shape.heap, payload)?, bitmap)?,
            data_type_clone_bytes(data_type)?,
        )?)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let (storage, validity) = storage(controls, data_type, cells, &shape)?;
        let owner = Accounted::from_admitted(
            ColumnData {
                data_type: data_type.clone(),
                domain,
                storage,
                validity,
            },
            memory,
        );
        check_cancellation(controls)?;
        Ok(Self(Arc::new(owner)))
    }
}
