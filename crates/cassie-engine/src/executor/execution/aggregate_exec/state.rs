use crate::types::numeric;

use crate::executor::batch::BatchRow;
use crate::executor::semantic::{compare_values, SemanticValue};
use crate::sql::ast::FunctionCall;
use crate::types::typed::TypedValue;
use crate::types::{ColumnName, Value};
use cassie_runtime::CassieError;

use super::bitwise;
use super::boolean;
use super::regression;
use super::retained_change::{value_retained_bytes, RetainedChange};
use super::statistical;
use super::{AggregateExecutionContext, AggregateSpec, QueryError};
use cassie_executor::aggregate::bitwise::BitwiseState;
use cassie_executor::aggregate::boolean::BooleanState;
use cassie_executor::aggregate::numeric::integer_overflow;
pub(super) use cassie_executor::aggregate::numeric::{AvgSum, NumericSum};
use cassie_executor::aggregate::regression::RegressionAccumulator;
use cassie_executor::aggregate::statistical::StatisticalAccumulator;

#[derive(Clone)]
pub(super) struct PartialAggregateGroup {
    pub(super) group_values: Vec<(ColumnName, Value)>,
    pub(super) accumulators: Vec<AggregateAccumulator>,
}

impl PartialAggregateGroup {
    pub(super) fn new(group_values: Vec<(ColumnName, Value)>, specs: &[AggregateSpec]) -> Self {
        Self {
            group_values,
            accumulators: specs
                .iter()
                .map(|spec| AggregateAccumulator::new(&spec.function))
                .collect(),
        }
    }

    /// Folds `row` into the accumulators and reports how their retained
    /// bytes changed.
    pub(super) fn update(
        &mut self,
        row: &BatchRow,
        specs: &[AggregateSpec],
        context: &AggregateExecutionContext<'_>,
    ) -> Result<RetainedChange, QueryError> {
        let mut change = RetainedChange::default();
        for (accumulator, spec) in self.accumulators.iter_mut().zip(specs) {
            change.absorb(accumulator.update(
                &spec.function,
                row,
                context.params,
                context.search_context,
                context.user_functions,
                context.session,
            )?);
        }
        Ok(change)
    }

    /// True when any accumulator must be folded in row order rather than
    /// merged from partitions.
    pub(super) fn requires_row_order(&self) -> bool {
        self.accumulators
            .iter()
            .any(AggregateAccumulator::requires_row_order)
    }

    /// Merges `other` into this group and reports how the retained
    /// accumulator bytes changed.
    pub(super) fn merge(&mut self, other: &Self) -> Result<RetainedChange, QueryError> {
        let mut change = RetainedChange::default();
        for (left, right) in self.accumulators.iter_mut().zip(&other.accumulators) {
            change.absorb(left.merge(right)?);
        }
        Ok(change)
    }
}

#[derive(Clone)]
pub(super) enum AggregateAccumulator {
    Boolean(BooleanState),
    Bitwise(BitwiseState),
    AnyValue {
        selected: Option<Value>,
    },
    Count {
        count: i64,
    },
    StringAgg {
        value: Option<String>,
    },
    Collection {
        kind: crate::sql::functions::CollectionAggregate,
        values: Vec<(Value, Option<Value>)>,
        seen_input: bool,
    },
    Sum {
        sum: NumericSum,
        seen: bool,
    },
    Avg {
        sum: AvgSum,
        count: usize,
    },
    MinMax {
        selected: Option<Value>,
        key: Option<SemanticValue>,
        max: bool,
    },
    /// `sum`/`avg` over `interval` inputs.
    Interval(cassie_executor::aggregate::interval::IntervalAggregate),
    Regression(RegressionAccumulator),
    Statistical(StatisticalAccumulator),
}

pub(super) fn retained_value_bytes(value: &Value) -> usize {
    value_retained_bytes(value)
}

pub(super) fn has_bytea_carrier(value: &Value) -> bool {
    let Value::String(text) = value else {
        return false;
    };
    text.strip_prefix("\\x")
        .is_some_and(|hex| hex.len() % 2 == 0 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

impl AggregateAccumulator {
    /// Accounted bytes for this accumulator, including a retained MIN/MAX
    /// value whose size depends on the input (for example long text).
    pub(super) fn retained_bytes(&self) -> usize {
        let inline = std::mem::size_of::<Self>();
        match self {
            Self::MinMax {
                selected: Some(value),
                key,
                ..
            } => inline
                .saturating_add(value_retained_bytes(value))
                .saturating_add(key.as_ref().map_or(0, SemanticValue::estimated_bytes)),
            Self::AnyValue {
                selected: Some(value),
            } => inline.saturating_add(value_retained_bytes(value)),
            Self::StringAgg { value: Some(value) } => inline.saturating_add(value.capacity()),
            Self::Collection { values, .. } => {
                inline.saturating_add(collected_values_bytes(values))
            }
            Self::Regression(_) => {
                inline.saturating_add(RegressionAccumulator::retained_heap_bytes())
            }
            Self::Statistical(state) => inline.saturating_add(state.retained_heap_bytes()),
            _ => inline,
        }
    }

    /// Folds `rows` in order through a fresh accumulator for `function`.
    #[cfg(test)]
    pub(super) fn evaluate(
        function: &FunctionCall,
        rows: &[BatchRow],
        context: &AggregateExecutionContext<'_>,
    ) -> Result<Value, QueryError> {
        Self::evaluate_owned(function, rows, context)
            .map(super::collection_json::AggregateOutput::into_value)
    }

    pub(super) fn evaluate_owned(
        function: &FunctionCall,
        rows: &[BatchRow],
        context: &AggregateExecutionContext<'_>,
    ) -> Result<super::collection_json::AggregateOutput, QueryError> {
        let is_regression =
            crate::sql::functions::function(&function.name).is_some_and(|metadata| {
                crate::sql::functions::regression::is_regression_function(metadata.id)
            });
        if is_regression && (function.is_distinct() || !function.order_by.is_empty()) {
            return Err(CassieError::Unsupported(
                "DISTINCT and aggregate-local ORDER BY are not supported for regression aggregates"
                    .into(),
            )
            .into());
        }
        if is_string_aggregate(function)
            || is_collection_aggregate(function)
            || function.is_distinct()
            || !function.order_by.is_empty()
        {
            return super::modifiers::evaluate(function, rows, context)
                .map(super::collection_json::AggregateOutput::from_value);
        }
        let mut key_memory = super::group_memory::GroupMemory::new(context.controls)?;
        // A retained accumulator must retire before the key reservation on errors.
        let mut accumulator = Self::new(function);
        let mut retained_key_bytes = 0;
        for row in rows {
            super::check_timeout(context.controls)?;
            let selected = accumulator.update_selected(function, row, context)?;
            #[cfg(test)]
            if let Some(observer) = context.after_partition_row {
                observer(0);
            }
            if selected.is_none() {
                continue;
            }
            let bytes = match &accumulator {
                Self::MinMax { key: Some(key), .. } => key.estimated_bytes(),
                Self::AnyValue {
                    selected: Some(value),
                } => cassie_runtime::memory::retained::value_clone_bytes(value)?,
                Self::Regression(_) => RegressionAccumulator::retained_heap_bytes(),
                Self::Statistical(state) => state.retained_heap_bytes(),
                _ => 0,
            };
            key_memory.resize(retained_key_bytes, bytes)?;
            retained_key_bytes = bytes;
            context.controls.aggregate_input_retained()?;
            super::check_timeout(context.controls)?;
        }
        super::check_timeout(context.controls)?;
        let value = accumulator.finish()?;
        Ok(super::collection_json::AggregateOutput::from_owned(
            value,
            key_memory.into_reservation(),
        ))
    }

    pub(super) fn new(function: &FunctionCall) -> Self {
        Self::new_with_arguments(function, &function.args)
    }

    pub(super) fn new_with_arguments(
        function: &FunctionCall,
        arguments: &[crate::sql::ast::Expr],
    ) -> Self {
        if let Some(state) = regression::accumulator_for(function) {
            return Self::Regression(state);
        }
        if let Some(state) = statistical::accumulator_for(function, arguments) {
            return Self::Statistical(state);
        }
        if let Some(state) = boolean::state_for(&function.name) {
            return Self::Boolean(state);
        }
        if let Some(state) = bitwise::state_for(function) {
            return Self::Bitwise(state);
        }
        if crate::sql::functions::function(&function.name)
            .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::AnyValue)
        {
            return Self::AnyValue { selected: None };
        }
        if is_string_aggregate(function) {
            return Self::StringAgg { value: None };
        }
        if matches!(
            crate::sql::functions::function(&function.name).map(|m| m.id),
            Some(crate::sql::functions::FunctionId::CollectionAggregate(_))
        ) {
            let Some(crate::sql::functions::FunctionId::CollectionAggregate(kind)) =
                crate::sql::functions::function(&function.name).map(|m| m.id)
            else {
                unreachable!("collection aggregate metadata exists")
            };
            return Self::Collection {
                kind,
                values: Vec::new(),
                seen_input: false,
            };
        }
        match function.name.to_ascii_lowercase().as_str() {
            "count" => Self::Count { count: 0 },
            "sum" => Self::Sum {
                sum: NumericSum::default(),
                seen: false,
            },
            "avg" => Self::Avg {
                sum: AvgSum::default(),
                count: 0,
            },
            "max" => Self::MinMax {
                selected: None,
                key: None,
                max: true,
            },
            _ => Self::MinMax {
                selected: None,
                key: None,
                max: false,
            },
        }
    }

    pub(super) fn update_values(
        &mut self,
        function: &FunctionCall,
        value: Value,
        new_key: Option<SemanticValue>,
        second_argument: Option<Value>,
    ) -> Result<RetainedChange, QueryError> {
        self.update_values_with_bytea(function, value, new_key, second_argument, false, false)
    }

    pub(super) fn update_values_with_bytea(
        &mut self,
        function: &FunctionCall,
        value: Value,
        new_key: Option<SemanticValue>,
        second_argument: Option<Value>,
        bytea: bool,
        array_input: bool,
    ) -> Result<RetainedChange, QueryError> {
        if let Some(change) = super::interval_aggregate::update(self, &value) {
            return change;
        }
        match self {
            Self::Interval(_) => {}
            Self::Statistical(state) => {
                let before = state.retained_heap_bytes();
                state.update(&function.name, &value)?;
                return Ok(RetainedChange {
                    before,
                    after: state.retained_heap_bytes(),
                });
            }
            Self::Regression(state) => {
                let second = second_argument.as_ref().ok_or_else(|| {
                    QueryError::General(format!("{} requires two FLOAT8 inputs", function.name))
                })?;
                state.update(&function.name, &value, second)?;
            }
            Self::Boolean(state) => match value {
                Value::Bool(value) => state.update(value),
                Value::Null => {}
                value => return Err(non_numeric_input(function, &value)),
            },
            Self::Bitwise(state) => state.update(&function.name, value)?,
            Self::AnyValue { selected } => {
                if selected.is_none() && !matches!(value, Value::Null) {
                    let change = RetainedChange::replaced(selected.as_ref(), &value, None, None);
                    *selected = Some(value);
                    return Ok(change);
                }
            }
            Self::Count { count } => {
                if !matches!(value, Value::Null) {
                    *count = count.checked_add(1).ok_or_else(integer_overflow)?;
                }
            }
            Self::StringAgg { value: output } => {
                return update_string_aggregate(output, function, value, second_argument, bytea);
            }
            Self::Collection {
                kind,
                values,
                seen_input,
            } => {
                *seen_input = true;
                return update_collection_values(
                    *kind,
                    values,
                    value,
                    second_argument,
                    array_input,
                );
            }
            Self::Sum { sum, seen } => update_sum(sum, seen, function, value)?,
            Self::Avg { sum, count } => update_average(sum, count, function, value)?,
            Self::MinMax { selected, key, max } => {
                if matches!(value, Value::Null) {
                    return Ok(RetainedChange::default());
                }
                let replace = selected.as_ref().is_none_or(|current| {
                    let ordering = key.as_ref().zip(new_key.as_ref()).map_or_else(
                        || compare_values(&value, current),
                        |(current, new)| new.cmp(current),
                    );
                    if *max {
                        ordering.is_gt()
                    } else {
                        ordering.is_lt()
                    }
                });
                if replace {
                    let change = RetainedChange::replaced(
                        selected.as_ref(),
                        &value,
                        key.as_ref(),
                        new_key.as_ref(),
                    );
                    *selected = Some(value);
                    *key = new_key;
                    return Ok(change);
                }
            }
        }
        Ok(RetainedChange::default())
    }

    fn merge(&mut self, other: &Self) -> Result<RetainedChange, QueryError> {
        match (self, other) {
            (Self::Boolean(state), Self::Boolean(later)) => state.merge(later)?,
            (Self::Bitwise(state), Self::Bitwise(later)) => state.merge(later)?,
            (
                Self::AnyValue { selected },
                Self::AnyValue {
                    selected: Some(value),
                },
            ) if selected.is_none() => {
                let change = RetainedChange::replaced(None, value, None, None);
                *selected = Some(value.clone());
                return Ok(change);
            }
            (Self::Interval(state), Self::Interval(later)) => state.merge(later)?,
            (Self::Regression(state), Self::Regression(later)) => state.merge(later)?,
            (Self::Statistical(state), Self::Statistical(later)) => {
                let before = state.retained_heap_bytes();
                state.merge(later)?;
                return Ok(RetainedChange {
                    before,
                    after: state.retained_heap_bytes(),
                });
            }
            (Self::Count { count }, Self::Count { count: other }) => {
                *count = count
                    .checked_add(*other)
                    .ok_or_else(|| QueryError::General("aggregate count overflow".to_string()))?;
            }
            (
                Self::Sum { sum, seen },
                Self::Sum {
                    sum: other_sum,
                    seen: other_seen,
                },
            ) => {
                sum.merge(other_sum)?;
                *seen = *seen || *other_seen;
            }
            (
                Self::Avg { sum, count },
                Self::Avg {
                    sum: other_sum,
                    count: other_count,
                },
            ) => {
                sum.merge(other_sum)?;
                *count += other_count;
            }
            (
                Self::MinMax { selected, key, max },
                Self::MinMax {
                    selected: Some(value),
                    key: other_key,
                    max: _,
                },
            ) => {
                let replace = selected.as_ref().is_none_or(|current| {
                    let ordering = key.as_ref().zip(other_key.as_ref()).map_or_else(
                        || compare_values(value, current),
                        |(current, other)| other.cmp(current),
                    );
                    if *max {
                        ordering.is_gt()
                    } else {
                        ordering.is_lt()
                    }
                });
                if replace {
                    let change = RetainedChange::replaced(
                        selected.as_ref(),
                        value,
                        key.as_ref(),
                        other_key.as_ref(),
                    );
                    *selected = Some(value.clone());
                    key.clone_from(other_key);
                    return Ok(change);
                }
            }
            _ => {}
        }
        Ok(RetainedChange::default())
    }

    pub(super) fn finish(self) -> Result<Value, QueryError> {
        Ok(match self {
            Self::Boolean(state) => state.finish(),
            Self::Bitwise(state) => state.finish(),
            Self::AnyValue { selected } | Self::MinMax { selected, .. } => {
                selected.unwrap_or(Value::Null)
            }
            Self::Count { count } => Value::Int64(count),
            Self::StringAgg { value } => value.map_or(Value::Null, Value::String),
            Self::Collection {
                kind,
                values,
                seen_input,
            } => finish_collection(kind, values, seen_input)?,
            Self::Sum { sum, seen } => {
                if seen {
                    sum.finish_value()?
                } else {
                    Value::Null
                }
            }
            Self::Avg { sum, count } => {
                if count == 0 {
                    Value::Null
                } else {
                    sum.finish_mean(count)?
                }
            }
            Self::Interval(state) => state.finish()?,
            Self::Regression(state) => state.finish(),
            Self::Statistical(state) => state.finish()?,
        })
    }

    /// True when this accumulator folded a float, so partitions of it cannot
    /// be merged without re-associating the row-order sum.
    pub(super) fn requires_row_order(&self) -> bool {
        match self {
            Self::Sum { sum, .. } => sum.requires_row_order(),
            Self::Avg { sum, .. } => sum.requires_row_order(),
            Self::Regression(_) => RegressionAccumulator::requires_row_order(),
            Self::Statistical(state) => state.requires_row_order(),
            Self::StringAgg { .. } | Self::Collection { .. } => true,
            Self::Boolean(_)
            | Self::Bitwise(_)
            | Self::AnyValue { .. }
            | Self::Count { .. }
            | Self::MinMax { .. }
            | Self::Interval(_) => false,
        }
    }

    pub(super) fn retained_heap_bytes(&self) -> Result<usize, QueryError> {
        Ok(match self {
            Self::MinMax {
                selected: Some(value),
                key,
                ..
            } => cassie_runtime::memory::retained::add(
                cassie_runtime::memory::retained::value_clone_bytes(value)?,
                key.as_ref().map_or(0, SemanticValue::estimated_bytes),
            )?,
            Self::StringAgg { value: Some(value) } => value.capacity(),
            Self::Collection { values, .. } => collected_values_bytes(values),
            Self::AnyValue {
                selected: Some(value),
            } => cassie_runtime::memory::retained::value_clone_bytes(value)?,
            Self::Regression(_) => RegressionAccumulator::retained_heap_bytes(),
            Self::Statistical(state) => state.retained_heap_bytes(),
            _ => 0,
        })
    }

    /// What adding `value` allocates besides the value itself.
    pub(super) fn growth_bytes(&self, value: &Value, delimiter: Option<&Value>) -> usize {
        match self {
            Self::StringAgg { value: held } => {
                let text = |value: &Value| match value {
                    Value::String(text) => text.len(),
                    _ => 0,
                };
                let (length, capacity) = held
                    .as_ref()
                    .map_or((0, 0), |held| (held.len(), held.capacity()));
                let needed = length
                    .saturating_add(text(value))
                    .saturating_add(delimiter.map_or(0, text))
                    .saturating_add(2);
                // The text moves to an allocation of at least twice the size, and
                // the smallest one holds eight bytes.
                if needed > capacity {
                    needed.max(capacity.saturating_mul(2)).max(8)
                } else {
                    0
                }
            }
            Self::Collection { values, .. } if values.len() == values.capacity() => values
                .capacity()
                .max(2)
                .saturating_mul(2)
                .saturating_mul(std::mem::size_of::<(Value, Option<Value>)>()),
            _ => 0,
        }
    }

    pub(super) fn finish_with_context(
        self,
        function: &FunctionCall,
        row: Option<&BatchRow>,
        context: &AggregateExecutionContext<'_>,
    ) -> Result<super::collection_json::AggregateOutput, QueryError> {
        match self {
            Self::Collection {
                kind,
                values,
                seen_input,
            } if kind != crate::sql::functions::CollectionAggregate::Array => {
                super::collection_json::finish_scoped(
                    function, row, context, kind, values, seen_input,
                )
            }
            _ => self
                .finish()
                .map(super::collection_json::AggregateOutput::from_value),
        }
    }
}

fn update_collection_values(
    kind: crate::sql::functions::CollectionAggregate,
    values: &mut Vec<(Value, Option<Value>)>,
    value: Value,
    second_argument: Option<Value>,
    array_input: bool,
) -> Result<RetainedChange, QueryError> {
    if kind == crate::sql::functions::CollectionAggregate::Array && array_input {
        validate_array_aggregate_input(values, &value)?;
    }
    if matches!(
        kind,
        crate::sql::functions::CollectionAggregate::JsonObject { .. }
    ) && matches!(value, Value::Null)
    {
        return Err(
            cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
                "22004",
                "JSON object aggregate key must not be null",
            ))
            .into(),
        );
    }
    let skip_strict_null = match kind {
        crate::sql::functions::CollectionAggregate::Json { strict, .. } => {
            strict && matches!(value, Value::Null)
        }
        crate::sql::functions::CollectionAggregate::JsonObject { strict, binary, .. } => {
            strict
                && second_argument.as_ref().is_some_and(|value| {
                    matches!(value, Value::Null)
                        || binary && matches!(value, Value::Json(serde_json::Value::Null))
                })
        }
        crate::sql::functions::CollectionAggregate::Array => false,
    };
    if let crate::sql::functions::CollectionAggregate::JsonObject {
        unique: true,
        binary,
        ..
    } = kind
    {
        if values.iter().any(|(key, _)| key == &value) {
            let message = if binary {
                "duplicate JSON object key value".to_string()
            } else {
                format!(
                    "duplicate JSON object key value: {}",
                    serde_json::to_string(&duplicate_key_diagnostic_json(&value))
                        .unwrap_or_else(|_| "null".into())
                )
            };
            return Err(
                cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
                    "22030", message,
                ))
                .into(),
            );
        }
    }
    if skip_strict_null {
        if matches!(
            kind,
            crate::sql::functions::CollectionAggregate::JsonObject { unique: true, .. }
        ) {
            return push_collected(values, (value, None));
        }
        return Ok(RetainedChange::default());
    }
    push_collected(values, (value, second_argument))
}

fn validate_array_aggregate_input(
    values: &[(Value, Option<Value>)],
    value: &Value,
) -> Result<(), QueryError> {
    let array = match value {
        Value::Null => {
            return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
                "22004",
                "cannot accumulate null arrays",
            ))
            .into());
        }
        Value::Array(array) => array,
        _ => return Ok(()),
    };
    if array.is_empty() {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "2202E",
            "cannot accumulate empty arrays",
        ))
        .into());
    }
    let prior_array = values.iter().find_map(|(prior, _)| match prior {
        Value::Array(array) => Some(array),
        _ => None,
    });
    if prior_array.is_some_and(|prior| prior.dimensions() != array.dimensions()) {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "2202E",
            "cannot accumulate arrays of different dimensionality",
        ))
        .into());
    }
    Ok(())
}

fn update_sum(
    sum: &mut NumericSum,
    seen: &mut bool,
    function: &FunctionCall,
    value: Value,
) -> Result<(), QueryError> {
    match value {
        Value::Int64(value) => {
            sum.add_int(value);
            *seen = true;
        }
        Value::Typed(TypedValue::Numeric(value)) => {
            sum.add_numeric(&value)?;
            *seen = true;
        }
        Value::Typed(TypedValue::Real(value)) => {
            sum.add_real(value);
            *seen = true;
        }
        Value::Float64(value) => {
            sum.add_float(value);
            *seen = true;
        }
        Value::Null => {}
        value => return Err(non_numeric_input(function, &value)),
    }
    Ok(())
}

// Preserve the existing error-key rendering independently of collection output conversion.
fn duplicate_key_diagnostic_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(value) => serde_json::Value::Bool(*value),
        Value::Int64(value) => serde_json::Value::Number((*value).into()),
        Value::Float64(value) => serde_json::Number::from_f64(*value)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::String(value) => serde_json::Value::String(value.clone()),
        Value::Json(value) => value.clone(),
        Value::Array(value) => value.to_nested_json(),
        Value::Vector(value) => {
            serde_json::to_value(value.values.clone()).unwrap_or(serde_json::Value::Null)
        }
        Value::Typed(value) => serde_json::Value::String(value.text()),
    }
}

fn collected_values_bytes(values: &Vec<(Value, Option<Value>)>) -> usize {
    values
        .iter()
        .map(|(a, b)| {
            value_retained_bytes(a).saturating_add(b.as_ref().map_or(0, value_retained_bytes))
        })
        .sum::<usize>()
        .saturating_add(
            values
                .capacity()
                .saturating_mul(std::mem::size_of::<(Value, Option<Value>)>()),
        )
}

/// Appends one collected pair and reports what only that added.
fn push_collected(
    values: &mut Vec<(Value, Option<Value>)>,
    pair: (Value, Option<Value>),
) -> Result<RetainedChange, QueryError> {
    let capacity = values.capacity();
    values.try_reserve(1).map_err(|error| {
        CassieError::ResourceLimit(format!(
            "unable to allocate collection aggregate values: {error}"
        ))
    })?;
    let slots = (values.capacity() - capacity)
        .saturating_mul(std::mem::size_of::<(Value, Option<Value>)>());
    let after = value_retained_bytes(&pair.0)
        .saturating_add(pair.1.as_ref().map_or(0, value_retained_bytes))
        .saturating_add(slots);
    values.push(pair);
    Ok(RetainedChange { before: 0, after })
}

fn finish_collection(
    kind: crate::sql::functions::CollectionAggregate,
    values: Vec<(Value, Option<Value>)>,
    seen_input: bool,
) -> Result<Value, QueryError> {
    if kind != crate::sql::functions::CollectionAggregate::Array {
        return super::collection_json::finish_unscoped(kind, values, seen_input);
    }
    if values.is_empty() {
        return Ok(Value::Null);
    }
    let values = values.into_iter().map(|(value, _)| value).collect();
    crate::types::array_value::SqlArray::from_nested_values(values)
        .map(Value::Array)
        .map_err(|error| QueryError::General(format!("array_agg: {error}")))
}

fn update_average(
    sum: &mut AvgSum,
    count: &mut usize,
    function: &FunctionCall,
    value: Value,
) -> Result<(), QueryError> {
    match value {
        Value::Int64(value) => {
            sum.add_int(value);
            *count += 1;
        }
        Value::Typed(TypedValue::Numeric(value)) => {
            sum.add_numeric(&value)?;
            *count += 1;
        }
        Value::Typed(TypedValue::Real(value)) => {
            sum.add_float(f64::from(value));
            *count += 1;
        }
        Value::Float64(value) => {
            sum.add_float(value);
            *count += 1;
        }
        Value::Null => {}
        value => return Err(non_numeric_input(function, &value)),
    }
    Ok(())
}

pub(super) fn is_string_aggregate(function: &FunctionCall) -> bool {
    crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::StringAgg)
}

fn is_collection_aggregate(function: &FunctionCall) -> bool {
    crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::CollectionAggregate(_)
        )
    })
}

pub(super) fn invalid_string_aggregate_input(function: &FunctionCall) -> QueryError {
    QueryError::General(format!(
        "function {}(text, text) does not exist",
        function.name.to_ascii_lowercase()
    ))
}

fn string_aggregate_size_error() -> QueryError {
    cassie_runtime::CassieError::ResourceLimit(
        "STRING_AGG result exceeds the query memory limit".into(),
    )
    .into()
}

fn update_string_aggregate(
    output: &mut Option<String>,
    function: &FunctionCall,
    value: Value,
    delimiter: Option<Value>,
    bytea: bool,
) -> Result<RetainedChange, QueryError> {
    if matches!(value, Value::Null) {
        return Ok(RetainedChange::default());
    }
    let Value::String(value) = value else {
        return Err(invalid_string_aggregate_input(function));
    };
    let delimiter = match delimiter {
        Some(Value::String(delimiter)) => delimiter,
        Some(Value::Null) | None => String::new(),
        Some(_) => return Err(invalid_string_aggregate_input(function)),
    };
    if bytea {
        let value_hex = bytea_hex_digits(&value)?;
        let delimiter_hex = if output.is_some() && !delimiter.is_empty() {
            bytea_hex_digits(&delimiter)?
        } else {
            ""
        };
        let had_value = output.is_some();
        let additional =
            value_hex
                .len()
                .saturating_add(if had_value { delimiter_hex.len() } else { 0 });
        let before = output.as_ref().map_or(0, String::capacity);
        let output = output.get_or_insert_with(|| String::from("\\x"));
        output.try_reserve(additional).map_err(|error| {
            CassieError::ResourceLimit(format!(
                "unable to allocate STRING_AGG bytea result: {error}"
            ))
        })?;
        if had_value {
            output.push_str(delimiter_hex);
        }
        output.push_str(value_hex);
        return Ok(RetainedChange {
            before,
            after: output.capacity(),
        });
    }
    let had_value = output.is_some();
    let separator_bytes = if had_value { delimiter.len() } else { 0 };
    let additional_bytes = separator_bytes
        .checked_add(value.len())
        .ok_or_else(string_aggregate_size_error)?;
    let output = output.get_or_insert_with(String::new);
    let before = output.capacity();
    output
        .try_reserve(additional_bytes)
        .map_err(|_| string_aggregate_size_error())?;
    if had_value {
        output.push_str(&delimiter);
    }
    output.push_str(&value);
    Ok(RetainedChange {
        before,
        after: output.capacity(),
    })
}

fn bytea_hex_digits(value: &str) -> Result<&str, QueryError> {
    let hex = value
        .strip_prefix("\\x")
        .ok_or_else(|| QueryError::General("invalid bytea input to STRING_AGG".into()))?;
    if hex.len() % 2 != 0 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(QueryError::General(
            "invalid bytea input to STRING_AGG".into(),
        ));
    }
    Ok(hex)
}

fn non_numeric_input(function: &FunctionCall, value: &Value) -> QueryError {
    QueryError::General(numeric::non_numeric_aggregate_input(&function.name, value))
}
