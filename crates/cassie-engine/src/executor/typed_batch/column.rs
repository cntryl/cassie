use cassie_core::request::accounted::Accounted as StorageAccounted;
use std::mem::size_of;
use std::sync::Arc;

use super::{
    check_cancellation, check_controls, check_lane_controls, invalid, owner_bytes, QueryError,
};
use crate::types::{DataType, Value};
use cassie_executor::validity::Validity;
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};

#[derive(Debug, Clone)]
pub(crate) struct Column(Arc<Accounted<ColumnData>>);

/// The integer join key's validated domains, borrowed for one probe.
pub(super) struct IntegerProbe<'a> {
    selection: Option<&'a [usize]>,
    gather: Option<&'a [usize]>,
    values: &'a [i64],
    validity: &'a Validity,
}

impl IntegerProbe<'_> {
    /// The cursor bounds the logical lane. Batch selection and gather
    /// construction have already validated each position in its own domain.
    #[inline]
    pub(super) fn key(&self, lane: usize) -> Option<i64> {
        let position = self.selection.map_or(lane, |positions| positions[lane]);
        let position = self
            .gather
            .map_or(position, |positions| positions[position]);
        self.validity
            .is_valid(position)
            .then(|| self.values[position])
    }
}

#[derive(Debug)]
struct ColumnData {
    data_type: DataType,
    domain: usize,
    storage: Storage,
    validity: Validity,
}

#[derive(Debug)]
enum Storage {
    Integer(Vec<i64>),
    Float(Vec<f64>),
    Boolean(Vec<u8>),
    Utf8 {
        bytes: String,
        offsets: Vec<usize>,
    },
    Scalar(Vec<Value>),
    Encoded {
        parent: Column,
        _source: Arc<StorageAccounted<cassie_storage::adapter::ValidatedEncodedField>>,
    },
    EncodedNumeric(Arc<StorageAccounted<cassie_storage::adapter::ValidatedEncodedField>>),
    EncodedBoolean(Arc<StorageAccounted<cassie_storage::adapter::ValidatedEncodedField>>),
    Constant(Value),
    Sequence {
        start: i64,
        step: i64,
    },
    Dictionary {
        entries: Column,
        codes: Arc<Accounted<Vec<usize>>>,
    },
    Slice {
        parent: Column,
        start: usize,
    },
    Gather {
        parent: Column,
        positions: Arc<Accounted<Vec<usize>>>,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Cell<'a> {
    Null,
    Integer(i64),
    Float(f64),
    Boolean(bool),
    Text(&'a str),
    Scalar(&'a Value),
}

impl Cell<'_> {
    pub(crate) fn to_owned(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Integer(value) => Value::Int64(value),
            Self::Float(value) => Value::Float64(value),
            Self::Boolean(value) => Value::Bool(value),
            Self::Text(value) => Value::String(value.to_owned()),
            Self::Scalar(value) => value.clone(),
        }
    }
}

impl Column {
    pub(super) fn finished_bytes(
        &self,
        controls: &QueryExecutionControls,
    ) -> Option<(usize, usize)> {
        fn spare<T>(values: &Vec<T>) -> Option<usize> {
            (values.capacity() - values.len()).checked_mul(size_of::<T>())
        }
        if !self.0.shares_tracker(controls) {
            return None;
        }
        let bytes = self.0.accounted_bytes();
        // Lane builders reserve a full page, even for a short final input.
        // The ordinary batch charge covers the logical length only.
        match &self.0.get().storage {
            Storage::Integer(values) => Some((bytes, spare(values)?)),
            Storage::Float(values) => Some((bytes, spare(values)?)),
            Storage::Boolean(values) => Some((bytes, spare(values)?)),
            Storage::Utf8 {
                bytes: text,
                offsets,
            } => Some((
                bytes,
                spare(offsets)?.checked_add(text.capacity() - text.len())?,
            )),
            Storage::Scalar(values) => Some((bytes, spare(values)?)),
            Storage::Constant(_) | Storage::Sequence { .. } => Some((bytes, 0)),
            Storage::Dictionary { entries, codes } if codes.shares_tracker(controls) => {
                let (owned, extra) = entries.finished_bytes(controls)?;
                Some((
                    bytes
                        .checked_add(codes.accounted_bytes())?
                        .checked_add(owned)?,
                    extra,
                ))
            }
            _ => None,
        }
    }

    pub(crate) fn from_values(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        values: &[Value],
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let column = Self::from_batch_values(controls, data_type, values)?;
        check_controls(controls)?;
        Ok(column)
    }

    /// [`Self::from_values`] for one column of a batch whose builder checks
    /// the deadline once for the batch; checks cancellation only.
    pub(super) fn from_batch_values(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        values: &[Value],
    ) -> Result<Self, QueryError> {
        check_cancellation(controls)?;
        validate_values(data_type, values)?;
        if let Some(first) = values.first() {
            if values.iter().all(|value| same_carrier(first, value)) {
                return Self::constant(controls, data_type, first, values.len());
            }
        }
        if matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ) && values.len() >= 2
        {
            if let (Value::Int64(start), Value::Int64(second)) = (&values[0], &values[1]) {
                if let Some(step) = second.checked_sub(*start) {
                    if values.iter().enumerate().all(|(lane, value)| {
                        let Ok(lane) = i128::try_from(lane) else { return false };
                        matches!(value, Value::Int64(value) if i128::from(*value) == i128::from(*start) + i128::from(step) * lane)
                    }) {
                        return Self::sequence(controls, data_type, *start, step, values.len());
                    }
                }
            }
        }
        if values.len() >= 16 && values.iter().all(DictionaryEntry::can_code) {
            if let Some(dictionary) = Self::dictionary_values(controls, data_type, values)? {
                return Ok(dictionary);
            }
        }
        Self::plain(controls, data_type, values)
    }

    /// [`Self::from_values`] for values the caller already made distinct, so
    /// neither a progression nor a repeat search can find anything.
    pub(crate) fn from_distinct_values(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        values: &[Value],
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        validate_values(data_type, values)?;
        let column = Self::plain(controls, data_type, values)?;
        check_controls(controls)?;
        Ok(column)
    }

    fn plain(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        values: &[Value],
    ) -> Result<Self, QueryError> {
        let domain = values.len();
        let payload = payload_bytes(data_type, values)?;
        let bitmap =
            if values.iter().any(Value::is_null) && values.iter().any(|value| !value.is_null()) {
                mul(domain.div_ceil(64), size_of::<u64>())?
            } else {
                0
            };
        let bytes = owner_bytes::<ColumnData>(add(
            add(payload, bitmap)?,
            data_type_clone_bytes(data_type)?,
        )?)?;
        let owner = Accounted::try_new(controls, bytes, || ColumnData {
            data_type: data_type.clone(),
            domain,
            storage: build_storage(data_type, values),
            validity: Validity::from_values(values),
        })?;
        check_cancellation(controls)?;
        Ok(Self(Arc::new(owner)))
    }

    pub(crate) fn len(&self) -> usize {
        self.0.get().domain
    }

    pub(crate) fn data_type(&self) -> &DataType {
        &self.0.get().data_type
    }

    /// The integer lanes and validity when they are stored directly.
    pub(super) fn integer_lanes(&self) -> Option<(&[i64], &Validity)> {
        let data = self.0.get();
        match &data.storage {
            Storage::Integer(values) if values.len() >= data.domain => {
                Some((values, &data.validity))
            }
            _ => None,
        }
    }

    /// Resolve only integer storage and one gather over it. Unlike the more
    /// general lane resolver, this never builds a dictionary validity owner.
    pub(super) fn integer_probe<'a>(
        &'a self,
        selection: Option<&'a [usize]>,
    ) -> Option<IntegerProbe<'a>> {
        let data = self.0.get();
        let (source, gather) = match &data.storage {
            Storage::Gather { parent, positions }
                if matches!(data.validity, Validity::AllValid) =>
            {
                (parent, Some(positions.get().get(..data.domain)?))
            }
            _ => (self, None),
        };
        let (values, validity) = source.integer_lanes()?;
        Some(IntegerProbe {
            selection,
            gather,
            values,
            validity,
        })
    }

    pub(crate) fn cell(&self, lane: usize) -> Result<Cell<'_>, QueryError> {
        let data = self.0.get();
        if lane >= data.domain {
            return Err(invalid("column lane is outside domain"));
        }
        if !data.validity.is_valid(lane) {
            return Ok(Cell::Null);
        }
        Ok(match &data.storage {
            Storage::Integer(values) => Cell::Integer(values[lane]),
            Storage::Float(values) => Cell::Float(values[lane]),
            Storage::Boolean(values) => Cell::Boolean(values[lane] != 0),
            Storage::Utf8 { bytes, offsets } => {
                Cell::Text(&bytes[offsets[lane]..offsets[lane + 1]])
            }
            Storage::Scalar(values) => Cell::Scalar(&values[lane]),
            Storage::Encoded { parent, .. } => return parent.cell(lane),
            Storage::EncodedBoolean(source) => {
                source.get().boolean_values().expect("Boolean owner")[lane]
                    .map_or(Cell::Null, Cell::Boolean)
            }
            Storage::EncodedNumeric(source) => {
                match source.get().numeric_values().expect("numeric owner") {
                    cassie_storage::adapter::NumericValues::Integer(values) => {
                        values[lane].map_or(Cell::Null, Cell::Integer)
                    }
                    cassie_storage::adapter::NumericValues::Float(values) => {
                        values[lane].map_or(Cell::Null, Cell::Float)
                    }
                }
            }
            Storage::Constant(value) => Cell::Scalar(value),
            Storage::Sequence { start, step } => {
                let value = i128::from(*start)
                    + i128::from(*step)
                        * i128::try_from(lane)
                            .map_err(|_| invalid("sequence position overflow"))?;
                Cell::Integer(i64::try_from(value).map_err(|_| invalid("sequence value overflow"))?)
            }
            Storage::Dictionary { entries, codes } => return entries.cell(codes.get()[lane]),
            Storage::Slice { parent, start } => return parent.cell(start + lane),
            Storage::Gather { parent, positions } => return parent.cell(positions.get()[lane]),
        })
    }
}

fn validate_values(data_type: &DataType, values: &[Value]) -> Result<(), QueryError> {
    for value in values {
        let valid = match (data_type, value) {
            (DataType::SmallInt, Value::Int64(value)) => i16::try_from(*value).is_ok(),
            (DataType::Int, Value::Int64(value)) => i32::try_from(*value).is_ok(),
            (_, Value::Null)
            | (DataType::BigInt | DataType::Float, Value::Int64(_))
            | (DataType::Float, Value::Float64(_))
            | (DataType::Boolean, Value::Bool(_))
            | (
                DataType::Text | DataType::Char { .. } | DataType::Varchar { .. },
                Value::String(_),
            ) => true,
            (
                DataType::Null
                | DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Boolean
                | DataType::Text
                | DataType::Char { .. }
                | DataType::Varchar { .. },
                _,
            ) => false,
            _ => true,
        };
        if !valid {
            return Err(invalid("value does not match declared native transport"));
        }
    }
    Ok(())
}

fn payload_bytes(
    data_type: &DataType,
    values: &[Value],
) -> Result<usize, cassie_runtime::CassieError> {
    if matches!(data_type, DataType::Float)
        && values.iter().any(|value| matches!(value, Value::Int64(_)))
    {
        return mul(values.len(), size_of::<Value>());
    }
    match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => {
            mul(values.len(), size_of::<i64>())
        }
        DataType::Float => mul(values.len(), size_of::<f64>()),
        DataType::Boolean => Ok(values.len()),
        DataType::Text | DataType::Char { .. } | DataType::Varchar { .. } => {
            values.iter().try_fold(
                mul(add(values.len(), 1)?, size_of::<usize>())?,
                |bytes, value| add(bytes, value.as_str().map_or(0, str::len)),
            )
        }
        _ => values
            .iter()
            .try_fold(mul(values.len(), size_of::<Value>())?, |bytes, value| {
                add(bytes, value_clone_bytes(value)?)
            }),
    }
}

fn build_storage(data_type: &DataType, values: &[Value]) -> Storage {
    if matches!(data_type, DataType::Float)
        && values.iter().any(|value| matches!(value, Value::Int64(_)))
    {
        return Storage::Scalar(values.to_vec());
    }
    match data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => Storage::Integer(
            values
                .iter()
                .map(|value| match value {
                    Value::Int64(value) => *value,
                    _ => 0,
                })
                .collect(),
        ),
        DataType::Float => Storage::Float(
            values
                .iter()
                .map(|value| match value {
                    Value::Float64(value) => *value,
                    _ => 0.0,
                })
                .collect(),
        ),
        DataType::Boolean => Storage::Boolean(
            values
                .iter()
                .map(|value| u8::from(matches!(value, Value::Bool(true))))
                .collect(),
        ),
        DataType::Text | DataType::Char { .. } | DataType::Varchar { .. } => {
            let len = values.iter().filter_map(Value::as_str).map(str::len).sum();
            let mut bytes = String::with_capacity(len);
            let mut offsets = Vec::with_capacity(values.len() + 1);
            offsets.push(0);
            for value in values {
                if let Some(text) = value.as_str() {
                    bytes.push_str(text);
                }
                offsets.push(bytes.len());
            }
            Storage::Utf8 { bytes, offsets }
        }
        _ => Storage::Scalar(values.to_vec()),
    }
}

fn same_carrier(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Float64(left), Value::Float64(right)) => left.to_bits() == right.to_bits(),
        (Value::Vector(_) | Value::Json(_), _) => false,
        _ => left == right,
    }
}

impl Column {
    /// A direct gather can retain the join's checked map without composing a view.
    pub(super) fn can_share_join_gather(&self) -> bool {
        !matches!(
            &self.0.get().storage,
            Storage::Gather { .. } | Storage::Slice { .. }
        )
    }

    /// Only an all-valid view over a direct parent can shed this gather layer.
    pub(super) fn composable_join_gather(&self) -> Option<(&Self, &Arc<Accounted<Vec<usize>>>)> {
        let data = self.0.get();
        let Storage::Gather { parent, positions } = &data.storage else {
            return None;
        };
        (matches!(data.validity, Validity::AllValid)
            && positions.get().len() == data.domain
            && parent.can_share_join_gather())
        .then_some((parent, positions))
    }

    /// Retains the map whose domain the join checked against this column.
    pub(super) fn gather_with_join_map(
        &self,
        controls: &QueryExecutionControls,
        positions: Arc<Accounted<Vec<usize>>>,
    ) -> Result<Self, QueryError> {
        self.view(
            controls,
            positions.get().len(),
            Storage::Gather {
                parent: self.clone(),
                positions,
            },
        )
    }

    /// All right lanes matched. Entry validity stays on the source column.
    pub(super) fn dictionary_with_join_map(
        &self,
        controls: &QueryExecutionControls,
        codes: Arc<Accounted<Vec<usize>>>,
    ) -> Result<Self, QueryError> {
        self.view(
            controls,
            codes.get().len(),
            Storage::Dictionary {
                entries: self.clone(),
                codes,
            },
        )
    }

    #[cfg(test)]
    pub(super) fn shares_position_owner(&self, other: &Self) -> bool {
        fn position_owner(column: &Column) -> Option<&Arc<Accounted<Vec<usize>>>> {
            match &column.0.get().storage {
                Storage::Gather { positions, .. }
                | Storage::Dictionary {
                    codes: positions, ..
                } => Some(positions),
                _ => None,
            }
        }

        position_owner(self)
            .zip(position_owner(other))
            .is_some_and(|(left, right)| Arc::ptr_eq(left, right))
    }

    pub(crate) fn gather(
        &self,
        controls: &QueryExecutionControls,
        positions: &[usize],
    ) -> Result<Self, QueryError> {
        if positions.iter().any(|position| *position >= self.len()) {
            return Err(invalid("gather code is outside parent domain"));
        }
        // Views carry no validity of their own, so a gather of a gather or a
        // slice reads the same cells as one gather of the underlying column,
        // without a lookup per nesting level on every cell read.
        let composed = match &self.0.get().storage {
            Storage::Gather {
                parent,
                positions: inner,
            } => Some((
                parent,
                positions.iter().map(|position| inner.get()[*position]),
            )),
            _ => None,
        };
        if let Some((parent, composed)) = composed {
            let _memory =
                controls.reserve_query_memory(mul(positions.len(), size_of::<usize>())?)?;
            return parent.gather(controls, &composed.collect::<Vec<_>>());
        }
        if let Storage::Slice { parent, start } = &self.0.get().storage {
            let _memory =
                controls.reserve_query_memory(mul(positions.len(), size_of::<usize>())?)?;
            let composed = positions
                .iter()
                .map(|position| start + position)
                .collect::<Vec<_>>();
            return parent.gather(controls, &composed);
        }
        let positions = super::shared_map(controls, positions)?;
        self.view(
            controls,
            positions.get().len(),
            Storage::Gather {
                parent: self.clone(),
                positions,
            },
        )
    }

    pub(crate) fn slice(
        &self,
        controls: &QueryExecutionControls,
        start: usize,
        len: usize,
    ) -> Result<Self, QueryError> {
        if start.checked_add(len).is_none_or(|end| end > self.len()) {
            return Err(invalid("slice is outside parent domain"));
        }
        self.view(
            controls,
            len,
            Storage::Slice {
                parent: self.clone(),
                start,
            },
        )
    }

    fn view(
        &self,
        controls: &QueryExecutionControls,
        domain: usize,
        storage: Storage,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let bytes = owner_bytes::<ColumnData>(data_type_clone_bytes(self.data_type())?)?;
        let owner = Accounted::try_new(controls, bytes, || ColumnData {
            data_type: self.data_type().clone(),
            domain,
            storage,
            validity: Validity::AllValid,
        })?;
        Ok(Self(Arc::new(owner)))
    }
}

/// Dictionary search works on both the original owned input and cells
/// borrowed from dimension pages. Only the chosen entries need ownership.
trait DictionaryEntry {
    fn can_code(&self) -> bool;
    fn same(&self, other: &Self) -> bool;
    fn valid(&self) -> bool;
    fn heap_bytes(&self) -> Result<usize, cassie_runtime::CassieError>;
    fn owned(&self) -> Value;
}

impl DictionaryEntry for Value {
    fn can_code(&self) -> bool {
        !matches!(self, Self::Json(_) | Self::Vector(_))
    }

    fn same(&self, other: &Self) -> bool {
        same_carrier(self, other)
    }

    fn valid(&self) -> bool {
        !self.is_null()
    }

    fn heap_bytes(&self) -> Result<usize, cassie_runtime::CassieError> {
        value_clone_bytes(self)
    }

    fn owned(&self) -> Value {
        self.clone()
    }
}

impl Column {
    fn dictionary_values<T: DictionaryEntry>(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        values: &[T],
    ) -> Result<Option<Self>, QueryError> {
        if values.len() < 16 {
            return Ok(None);
        }
        let bytes = mul(
            values.len(),
            add(2 * size_of::<usize>(), size_of::<bool>())?,
        )?;
        let mut memory = controls.reserve_query_memory(bytes)?;
        let mut entries = Vec::<&T>::with_capacity(values.len());
        let mut codes = Vec::with_capacity(values.len());
        let mut flags = Vec::with_capacity(values.len());
        // Sorted and clustered inputs repeat the previous lane's value, so try
        // its code before searching every entry.
        let mut previous = None;
        for (lane, value) in values.iter().enumerate() {
            check_lane_controls(controls, lane)?;
            let repeated = previous.filter(|&code: &usize| entries[code].same(value));
            let code = if let Some(code) =
                repeated.or_else(|| entries.iter().position(|entry| entry.same(value)))
            {
                code
            } else {
                if entries.len() >= 64 {
                    return Ok(None);
                }
                entries.push(value);
                entries.len() - 1
            };
            previous = Some(code);
            codes.push(code);
            flags.push(value.valid());
        }
        if entries.len() > values.len() / 4 {
            return Ok(None);
        }
        memory.try_grow(mul(entries.len(), size_of::<Value>())?)?;
        for value in &entries {
            memory.try_grow(value.heap_bytes()?)?;
        }
        let entries = entries
            .into_iter()
            .map(DictionaryEntry::owned)
            .collect::<Vec<_>>();
        let column = Self::from_values(controls, data_type, &entries)?;
        Ok(Some(column.dictionary(controls, &codes, &flags)?))
    }

    pub(crate) fn constant(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        value: &Value,
        domain: usize,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        validate_values(data_type, std::slice::from_ref(value))?;
        let bytes = owner_bytes::<ColumnData>(add(
            value_clone_bytes(value)?,
            data_type_clone_bytes(data_type)?,
        )?)?;
        Ok(Self(Arc::new(Accounted::try_new(controls, bytes, || {
            ColumnData {
                data_type: data_type.clone(),
                domain,
                storage: Storage::Constant(value.clone()),
                validity: if value.is_null() {
                    Validity::AllNull
                } else {
                    Validity::AllValid
                },
            }
        })?)))
    }

    pub(crate) fn sequence(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        start: i64,
        step: i64,
        domain: usize,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        if !matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ) {
            return Err(invalid("sequence requires an integer logical type"));
        }
        if domain != 0 {
            let count =
                i128::try_from(domain - 1).map_err(|_| invalid("sequence domain overflow"))?;
            let last = i128::from(step)
                .checked_mul(count)
                .and_then(|delta| i128::from(start).checked_add(delta))
                .and_then(|value| i64::try_from(value).ok())
                .ok_or_else(|| invalid("sequence value overflow"))?;
            validate_values(data_type, &[Value::Int64(start), Value::Int64(last)])?;
        }
        Ok(Self(Arc::new(Accounted::try_new(
            controls,
            owner_bytes::<ColumnData>(0)?,
            || ColumnData {
                data_type: data_type.clone(),
                domain,
                storage: Storage::Sequence { start, step },
                validity: Validity::AllValid,
            },
        )?)))
    }

    pub(crate) fn dictionary(
        &self,
        controls: &QueryExecutionControls,
        codes: &[usize],
        validity: &[bool],
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        if codes.len() != validity.len() || codes.iter().any(|code| *code >= self.len()) {
            return Err(invalid("dictionary code or validity domain is malformed"));
        }
        let codes = super::shared_map(controls, codes)?;
        let bitmap_bytes =
            if validity.iter().all(|valid| *valid) || validity.iter().all(|valid| !*valid) {
                0
            } else {
                mul(validity.len().div_ceil(64), size_of::<u64>())?
            };
        let bytes = owner_bytes::<ColumnData>(add(
            bitmap_bytes,
            data_type_clone_bytes(self.data_type())?,
        )?)?;
        Ok(Self(Arc::new(Accounted::try_new(controls, bytes, || {
            ColumnData {
                data_type: self.data_type().clone(),
                domain: validity.len(),
                storage: Storage::Dictionary {
                    entries: self.clone(),
                    codes,
                },
                validity: Validity::from_flags(validity),
            }
        })?)))
    }
}

impl Column {
    pub(crate) fn from_encoded(
        controls: &QueryExecutionControls,
        data_type: &DataType,
        source: &Arc<StorageAccounted<cassie_storage::adapter::ValidatedEncodedField>>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let field = source.get();
        if field.raw().is_empty() || field.storage_type().is_empty() {
            return Err(invalid("encoded owner lacks validated framing"));
        }
        if let Some(numeric) = field.numeric_values() {
            match (data_type, numeric) {
                (
                    DataType::SmallInt | DataType::Int,
                    cassie_storage::adapter::NumericValues::Integer(values),
                ) => {
                    for value in values.iter().flatten() {
                        check_controls(controls)?;
                        let valid = if matches!(data_type, DataType::SmallInt) {
                            i16::try_from(*value).is_ok()
                        } else {
                            i32::try_from(*value).is_ok()
                        };
                        if !valid {
                            return Err(invalid(
                                "encoded integer does not match declared transport",
                            ));
                        }
                    }
                }
                (
                    DataType::BigInt | DataType::Float,
                    cassie_storage::adapter::NumericValues::Integer(_),
                )
                | (DataType::Float, cassie_storage::adapter::NumericValues::Float(_)) => {}
                _ => return Err(invalid("encoded numeric does not match declared transport")),
            }
            return Ok(Self(Arc::new(Accounted::try_new(
                controls,
                owner_bytes::<ColumnData>(data_type_clone_bytes(data_type)?)?,
                || ColumnData {
                    data_type: data_type.clone(),
                    domain: numeric.len(),
                    storage: Storage::EncodedNumeric(Arc::clone(source)),
                    validity: Validity::AllValid,
                },
            )?)));
        }
        if let Some(values) = field.boolean_values() {
            if data_type != &DataType::Boolean {
                return Err(invalid("encoded Boolean does not match declared transport"));
            }
            return Ok(Self(Arc::new(Accounted::try_new(
                controls,
                owner_bytes::<ColumnData>(data_type_clone_bytes(data_type)?)?,
                || ColumnData {
                    data_type: data_type.clone(),
                    domain: values.len(),
                    storage: Storage::EncodedBoolean(Arc::clone(source)),
                    validity: Validity::AllValid,
                },
            )?)));
        }
        let mut memory =
            controls.reserve_query_memory(mul(field.values().len(), size_of::<Value>())?)?;
        let mut values = Vec::with_capacity(field.values().len());
        for value in field.values() {
            check_controls(controls)?;
            memory.try_grow(cassie_runtime::accounted::json::retained_bytes(value)?)?;
            let mut value = crate::executor::scan::try_json_to_typed_value(value, data_type)?;
            crate::executor::scan::hydrate_character_array_value(
                &mut value,
                data_type,
                controls,
                &mut memory,
            )?;
            values.push(value);
        }
        let parent = Self::from_values(controls, data_type, &values)?;
        parent.view(
            controls,
            parent.len(),
            Storage::Encoded {
                parent: parent.clone(),
                _source: Arc::clone(source),
            },
        )
    }
}

#[cfg(test)]
#[path = "column/boolean_tests.rs"]
mod boolean_tests;

#[path = "column/lanes.rs"]
mod lanes;

mod dimension;

#[cfg(test)]
#[path = "column/view_tests.rs"]
mod view_tests;

mod resolved;
pub(crate) use resolved::{Lanes, Slot};

#[cfg(test)]
#[path = "column/dictionary_tests.rs"]
mod dictionary_tests;
