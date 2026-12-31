//! Global DISTINCT and per-aggregate ordering on the controlled scalar fallback.

use crate::types::semantic_index::KeyedSet;
use std::cmp::Ordering;
use std::mem::size_of;

use cassie_runtime::CassieError;

use crate::executor::batch::BatchRow;
use crate::executor::filter;
use crate::executor::semantic::SemanticValue;
use crate::sql::ast::{Expr, FunctionCall, NullsOrder, SortDirection};
use crate::types::composite::RecordKey;
use crate::types::typed::TypedValue;
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, serialized_json_bytes, value_clone_bytes};

use super::state::AggregateAccumulator;
use super::{check_timeout, AggregateExecutionContext, QueryError};

struct Seen {
    keys: KeyedSet<Vec<SemanticValue>>,
    memory: QueryMemoryReservation,
}

impl Seen {
    fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Ok(Self {
            keys: KeyedSet::new(Some(controls))?,
            memory: controls.reserve_query_memory(0)?,
        })
    }

    fn insert(
        &mut self,
        value: &Value,
        array_key: Option<&SemanticValue>,
        additional: Option<&Value>,
        controls: &QueryExecutionControls,
    ) -> Result<bool, QueryError> {
        check_timeout(controls)?;
        let additional_bytes = additional.map(key_bound).transpose()?.unwrap_or_default();
        let bytes = add(add(key_bound(value)?, additional_bytes)?, 64)?;
        let candidate = controls.reserve_query_memory(bytes)?;
        let primary = match array_key {
            Some(key) => key.clone(),
            None => scalar_key(value, controls)?,
        };
        let mut key = vec![primary];
        if let Some(additional) = additional {
            key.push(scalar_key(additional, controls)?);
        }
        if self.keys.contains(&key) {
            return Ok(false);
        }
        self.keys.insert(key)?;
        self.memory.absorb(candidate);
        check_timeout(controls)?;
        Ok(true)
    }
}

fn key_bound(value: &Value) -> Result<usize, QueryError> {
    Ok(match value {
        Value::String(text) => text.len().max(27),
        Value::Vector(vector) => mul(vector.values.len(), size_of::<u32>())?,
        // JSON-backed arrays may retain both semantic slots and escaped element text.
        Value::Json(json) => add(
            mul(value_clone_bytes(value)?, 2)?,
            add(mul(serialized_json_bytes(json)?, 2)?, 128)?,
        )?,
        Value::Null | Value::Bool(_) | Value::Int64(_) | Value::Float64(_) => 0,
        Value::Typed(TypedValue::Record(record)) => {
            if RecordKey::needs_jsonb_key_admission(record) {
                0
            } else {
                RecordKey::allocation_bound(record)
            }
        }
        Value::Typed(typed) => typed.heap_bytes(),
        Value::Array(_) => add(value_clone_bytes(value)?, 128)?,
    })
}

fn scalar_key(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<SemanticValue, QueryError> {
    match value {
        Value::String(text) => Ok(SemanticValue::String(text.clone())),
        _ => Ok(crate::executor::semantic::typed_value(
            value,
            None,
            Some(controls),
        )?),
    }
}

fn allocation_error(owner: &str, error: &impl std::fmt::Display) -> QueryError {
    CassieError::ResourceLimit(format!("unable to allocate {owner}: {error}")).into()
}

struct OrderedInput {
    value: Option<Value>,
    delimiter: Option<Value>,
    array_key: Option<SemanticValue>,
    keys: Vec<SemanticValue>,
    bytea: bool,
    array_input: bool,
}

struct AggregateInput {
    value: Value,
    delimiter: Option<Value>,
    array_key: Option<SemanticValue>,
    bytea: bool,
    array_input: bool,
}

struct PreparedInput {
    aggregate: AggregateInput,
    input_memory: QueryMemoryReservation,
    key_memory: QueryMemoryReservation,
}

struct ModifierAccumulator {
    seen: Seen,
    accumulator: AggregateAccumulator,
    state_memory: QueryMemoryReservation,
    inputs: Vec<OrderedInput>,
    memory: QueryMemoryReservation,
}

fn prepare_input(
    function: &FunctionCall,
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<PreparedInput, QueryError> {
    let input_memory = context
        .controls
        .reserve_query_memory(input_bound(function, row, context)?)?;
    let value = super::state_input::selected_row_input(function, row, context)?;
    let delimiter = crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| {
            metadata.id == crate::sql::functions::FunctionId::StringAgg
                || matches!(
                    metadata.id,
                    crate::sql::functions::FunctionId::CollectionAggregate(
                        crate::sql::functions::CollectionAggregate::JsonObject { .. }
                    )
                )
        })
        .then(|| super::state_input::selected_row_argument(function, 1, row, context))
        .transpose()?;
    let bytea = crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::StringAgg)
        && (function.args.first().is_some_and(|argument| {
            crate::executor::array_order::expression_type_with_parameter_oids(
                row,
                argument,
                context.user_functions,
                context.parameter_type_oids,
            ) == Some(crate::types::DataType::Bytea)
        }) || super::state::has_bytea_carrier(&value)
            && delimiter
                .as_ref()
                .is_some_and(super::state::has_bytea_carrier));
    let array_input = crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::CollectionAggregate(
                crate::sql::functions::CollectionAggregate::Array
            )
        ) && function.args.first().is_some_and(|argument| {
            matches!(
                crate::executor::array_order::expression_type_with_parameter_oids(
                    row,
                    argument,
                    context.user_functions,
                    context.parameter_type_oids,
                ),
                Some(crate::types::DataType::Array(_))
            )
        })
    });
    let key_memory = context.controls.reserve_query_memory(add(
        add(
            key_bound(&value)?,
            delimiter
                .as_ref()
                .map(key_bound)
                .transpose()?
                .unwrap_or_default(),
        )?,
        64,
    )?)?;
    let array_key = function
        .args
        .first()
        .map(|argument| semantic_key(row, argument, &value, context))
        .transpose()?
        .filter(|key| {
            matches!(
                key,
                SemanticValue::Array(_)
                    | SemanticValue::SqlArray { .. }
                    | SemanticValue::Jsonb(_)
                    | SemanticValue::JsonbArray(_)
                    | SemanticValue::Record(_)
                    | SemanticValue::Typed(crate::types::typed::TypedKey::Record(_))
            )
        });
    Ok(PreparedInput {
        aggregate: AggregateInput {
            value,
            delimiter,
            array_key,
            bytea,
            array_input,
        },
        input_memory,
        key_memory,
    })
}

impl ModifierAccumulator {
    fn new(
        function: &FunctionCall,
        context: &AggregateExecutionContext<'_>,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            seen: Seen::new(context.controls)?,
            state_memory: context.controls.reserve_query_memory(0)?,
            accumulator: AggregateAccumulator::new(function),
            memory: context.controls.reserve_query_memory(0)?,
            inputs: Vec::new(),
        })
    }

    fn push_row(
        &mut self,
        function: &FunctionCall,
        row: &BatchRow,
        context: &AggregateExecutionContext<'_>,
    ) -> Result<(), QueryError> {
        if !super::state_input::row_filter_matches(function, row, context)? {
            return Ok(());
        }
        let prepared = prepare_input(function, row, context)?;
        if function.is_distinct()
            && !self.seen.insert(
                &prepared.aggregate.value,
                prepared.aggregate.array_key.as_ref(),
                prepared.aggregate.delimiter.as_ref(),
                context.controls,
            )?
        {
            return Ok(());
        }
        if function.order_by.is_empty() {
            transition(
                &mut self.accumulator,
                &mut self.state_memory,
                function,
                prepared.aggregate,
                context.controls,
            )?;
            #[cfg(test)]
            if let Some(observer) = context.after_partition_row {
                observer(self.seen.keys.len());
            }
            return Ok(());
        }
        self.push_ordered_input(function, row, context, prepared)?;
        #[cfg(test)]
        if let Some(observer) = context.after_partition_row {
            observer(self.inputs.len());
        }
        Ok(())
    }

    fn push_ordered_input(
        &mut self,
        function: &FunctionCall,
        row: &BatchRow,
        context: &AggregateExecutionContext<'_>,
        prepared: PreparedInput,
    ) -> Result<(), QueryError> {
        let PreparedInput {
            aggregate,
            input_memory,
            key_memory,
        } = prepared;
        self.memory.try_grow(add(
            add(
                value_clone_bytes(&aggregate.value)?,
                aggregate
                    .delimiter
                    .as_ref()
                    .map(value_clone_bytes)
                    .transpose()?
                    .unwrap_or_default(),
            )?,
            mul(function.order_by.len(), size_of::<SemanticValue>())?,
        )?)?;
        if let Some(key) = &aggregate.array_key {
            self.memory.try_grow(key.estimated_bytes())?;
        }
        let keys = ordered_keys(
            function,
            row,
            &aggregate.value,
            aggregate.array_key.as_ref(),
            context,
            &mut self.memory,
        )?;
        grow_ordered_inputs(&mut self.inputs, &mut self.memory)?;
        self.inputs.push(OrderedInput {
            value: Some(aggregate.value),
            delimiter: aggregate.delimiter,
            array_key: aggregate.array_key,
            keys,
            bytea: aggregate.bytea,
            array_input: aggregate.array_input,
        });
        self.memory.absorb(input_memory);
        self.memory.absorb(key_memory);
        Ok(())
    }

    fn finish(
        mut self,
        function: &FunctionCall,
        row: Option<&BatchRow>,
        context: &AggregateExecutionContext<'_>,
    ) -> Result<super::collection_json::AggregateOutput, QueryError> {
        if !self.inputs.is_empty() {
            let (indices, _sort_memory) = sorted_indices(&self.inputs, function, context.controls)?;
            for index in indices {
                check_timeout(context.controls)?;
                let input = &mut self.inputs[index];
                transition(
                    &mut self.accumulator,
                    &mut self.state_memory,
                    function,
                    AggregateInput {
                        value: input
                            .value
                            .take()
                            .expect("each sorted input is visited once"),
                        delimiter: input.delimiter.take(),
                        array_key: input.array_key.take(),
                        bytea: input.bytea,
                        array_input: input.array_input,
                    },
                    context.controls,
                )?;
            }
        }
        check_timeout(context.controls)?;
        self.accumulator.finish_with_context(function, row, context)
    }
}

pub(super) fn evaluate(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
) -> Result<Value, QueryError> {
    evaluate_owned(function, rows, context).map(super::collection_json::AggregateOutput::into_value)
}

pub(super) fn evaluate_owned(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
) -> Result<super::collection_json::AggregateOutput, QueryError> {
    let mut accumulator = ModifierAccumulator::new(function, context)?;
    for row in rows {
        check_timeout(context.controls)?;
        accumulator.push_row(function, row, context)?;
    }
    accumulator.finish(function, rows.first(), context)
}

fn ordered_keys(
    function: &FunctionCall,
    row: &BatchRow,
    value: &Value,
    array_key: Option<&SemanticValue>,
    context: &AggregateExecutionContext<'_>,
    memory: &mut QueryMemoryReservation,
) -> Result<Vec<SemanticValue>, QueryError> {
    let mut keys = Vec::with_capacity(function.order_by.len());
    for order in &function.order_by {
        check_timeout(context.controls)?;
        let same_input = function
            .args
            .first()
            .is_some_and(|input| input.structurally_eq(&order.expr));
        if same_input {
            memory.try_grow(add(key_bound(value)?, 64)?)?;
            keys.push(match array_key {
                Some(key) => key.clone(),
                None => scalar_key(value, context.controls)?,
            });
        } else {
            let temporary = context.controls.reserve_query_memory(expression_bound(
                &order.expr,
                row,
                context,
            )?)?;
            let value = filter::evaluate_expr_value(
                row,
                &order.expr,
                context.params,
                context.search_context,
                context.user_functions,
                context.session,
                None,
            )?;
            memory.try_grow(add(key_bound(&value)?, 64)?)?;
            keys.push(semantic_key(row, &order.expr, &value, context)?);
            drop(value);
            drop(temporary);
        }
    }
    Ok(keys)
}

fn grow_ordered_inputs(
    inputs: &mut Vec<OrderedInput>,
    memory: &mut QueryMemoryReservation,
) -> Result<(), QueryError> {
    if inputs.len() == inputs.capacity() {
        let old = inputs.capacity();
        let next = old.max(1).checked_mul(2).ok_or_else(|| {
            QueryError::from(CassieError::ResourceLimit(
                "aggregate input capacity overflow".into(),
            ))
        })?;
        memory.try_grow(mul(next, size_of::<OrderedInput>())?)?;
        inputs
            .try_reserve_exact(next - inputs.len())
            .map_err(|error| allocation_error("ordered aggregate inputs", &error))?;
        let actual = inputs.capacity();
        if actual > next {
            memory.try_grow(mul(actual - next, size_of::<OrderedInput>())?)?;
        }
        memory.shrink_to(memory.bytes() - mul(old, size_of::<OrderedInput>())?);
    }
    Ok(())
}

fn input_bound(
    function: &FunctionCall,
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<usize, QueryError> {
    Ok(function.args.iter().try_fold(0, |bytes, expression| {
        add(bytes, expression_bound(expression, row, context)?)
    })?)
}

pub(super) fn expression_bound(
    expression: &Expr,
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<usize, QueryError> {
    check_timeout(context.controls)?;
    match expression {
        Expr::Column(name) => return Ok(row.get(name).map_or(Ok(0), value_clone_bytes)?),
        Expr::Param(index) => {
            return Ok(context
                .params
                .get(*index)
                .map_or(Ok(0), value_clone_bytes)?)
        }
        Expr::StringLiteral(text) => return Ok(text.len()),
        _ => {}
    }
    let mut children = 0;
    expression.try_visit_children(|child| {
        children = add(children, expression_bound(child, row, context)?)?;
        Ok::<_, QueryError>(())
    })?;
    if let Expr::Function(function) = expression {
        if context
            .user_functions
            .contains_key(&function.name.to_ascii_lowercase())
        {
            return Err(CassieError::Unsupported(
                "SQL-defined function expressions in retained aggregate modifiers require #830/#849 resource qualification".into(),
            ).into());
        }
        if function.name.eq_ignore_ascii_case("upper")
            || function.name.eq_ignore_ascii_case("lower")
        {
            let text = match function.args.first() {
                Some(Expr::Column(name)) => row.get(name).and_then(value_text),
                Some(Expr::Param(index)) => context.params.get(*index).and_then(value_text),
                Some(Expr::StringLiteral(text)) => Some(text.as_str()),
                _ => None,
            };
            if let Some(text) = text {
                let output = text.chars().try_fold(0, |bytes, character| {
                    let next: usize = if function.name.eq_ignore_ascii_case("upper") {
                        character.to_uppercase().map(char::len_utf8).sum()
                    } else {
                        character.to_lowercase().map(char::len_utf8).sum()
                    };
                    add(bytes, next)
                })?;
                return Ok(add(children, output)?);
            }
        }
    }
    // Scalar evaluation can retain its operand backing while creating its result.
    Ok(add(mul(children, 2)?, 64)?)
}

fn value_text(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(text),
        _ => None,
    }
}

fn semantic_key(
    row: &BatchRow,
    expression: &Expr,
    value: &Value,
    context: &AggregateExecutionContext<'_>,
) -> Result<SemanticValue, QueryError> {
    Ok(crate::executor::array_order::key_with_parameter_oids(
        row,
        expression,
        value,
        context.user_functions,
        context.parameter_type_oids,
        Some(context.controls),
    )?)
}

fn transition(
    accumulator: &mut AggregateAccumulator,
    memory: &mut QueryMemoryReservation,
    function: &FunctionCall,
    input: AggregateInput,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let AggregateInput {
        value,
        delimiter,
        array_key: key,
        bytea,
        array_input,
    } = input;
    let mut retained_bytes = if matches!(accumulator, AggregateAccumulator::Collection { .. }) {
        super::state::retained_value_bytes(&value)
    } else {
        value_clone_bytes(&value)?
    };
    if let Some(delimiter) = &delimiter {
        retained_bytes = add(
            retained_bytes,
            if matches!(accumulator, AggregateAccumulator::Collection { .. }) {
                super::state::retained_value_bytes(delimiter)
            } else {
                value_clone_bytes(delimiter)?
            },
        )?;
    }
    let candidate = controls.reserve_query_memory(add(
        add(
            retained_bytes,
            key.as_ref().map_or(0, SemanticValue::estimated_bytes),
        )?,
        accumulator.growth_bytes(&value, delimiter.as_ref()),
    )?)?;
    let held = memory.bytes();
    let change = accumulator.update_values_with_bytea(
        function,
        value,
        key,
        delimiter,
        bytea,
        array_input,
    )?;
    memory.absorb(candidate);
    // Measuring everything a collection holds for each of its values would
    // make it quadratic.
    let retained = if matches!(accumulator, AggregateAccumulator::Collection { .. }) {
        change.applied_to(held)
    } else {
        accumulator.retained_heap_bytes()?
    };
    // An exact running total can outgrow the value that it takes in.
    if let Some(growth) = retained.checked_sub(memory.bytes()) {
        memory.try_grow(growth)?;
    } else {
        memory.shrink_to(retained);
    }
    controls.aggregate_input_retained()?;
    Ok(())
}

fn sorted_indices(
    inputs: &[OrderedInput],
    function: &FunctionCall,
    controls: &QueryExecutionControls,
) -> Result<(Vec<usize>, QueryMemoryReservation), QueryError> {
    let memory = controls.reserve_query_memory(mul(inputs.len(), 2 * size_of::<usize>())?)?;
    let mut indices = (0..inputs.len()).collect::<Vec<_>>();
    let mut scratch = vec![0; inputs.len()];
    let mut width = 1;
    while width < inputs.len() {
        for start in (0..inputs.len()).step_by(width.saturating_mul(2)) {
            let middle = start.saturating_add(width).min(inputs.len());
            let end = middle.saturating_add(width).min(inputs.len());
            let (mut left, mut right) = (start, middle);
            for output in &mut scratch[start..end] {
                check_timeout(controls)?;
                if right == end
                    || left < middle
                        && compare(&inputs[indices[left]], &inputs[indices[right]], function)
                            != Ordering::Greater
                {
                    *output = indices[left];
                    left += 1;
                } else {
                    *output = indices[right];
                    right += 1;
                }
            }
        }
        std::mem::swap(&mut indices, &mut scratch);
        width = width.saturating_mul(2);
    }
    check_timeout(controls)?;
    Ok((indices, memory))
}

fn compare(left: &OrderedInput, right: &OrderedInput, function: &FunctionCall) -> Ordering {
    for ((left, right), order) in left.keys.iter().zip(&right.keys).zip(&function.order_by) {
        let nulls_first = order
            .nulls
            .map_or(matches!(order.direction, SortDirection::Desc), |nulls| {
                nulls == NullsOrder::First
            });
        let ordering = match (left.is_null(), right.is_null()) {
            (true, false) => {
                if nulls_first {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (false, true) => {
                if nulls_first {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (true, true) => Ordering::Equal,
            (false, false) => {
                let ordering = left.cmp(right);
                if matches!(order.direction, SortDirection::Desc) {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod key_admission_tests {
    use super::*;
    use crate::types::{CompositeRef, DataType, RecordValue};

    #[test]
    fn should_admit_jsonb_record_distinct_key_tokens_before_construction() {
        // Arrange
        let descriptor = CompositeRef::new(crate::types::CompositeType::anonymous(vec![
            DataType::Jsonb,
        ]));
        let record = RecordValue::new(
            descriptor,
            vec![Value::Json(serde_json::Value::Array(
                vec![serde_json::Value::Bool(true); 64],
            ))],
        )
        .expect("one JSONB field");
        let exact = RecordKey::allocation_bound(&record) + RecordKey::owner_bytes();
        let value = Value::Typed(TypedValue::Record(record));
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                &crate::config::CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..crate::config::CassieRuntimeLimits::default()
                },
                std::time::Instant::now(),
            )
        };
        let fitting = controls(exact);
        let short = controls(exact - 1);

        // Act
        let denied = scalar_key(&value, &short);
        let key = scalar_key(&value, &fitting).expect("exact key allowance");
        let shared = key.clone();
        let retained = fitting.current_query_memory_bytes();
        drop(key);
        let after_original_drop = fitting.current_query_memory_bytes();
        drop(shared);

        // Assert
        assert!(denied.is_err());
        assert_eq!(short.current_query_memory_bytes(), 0);
        assert!(retained > 0);
        assert_eq!(after_original_drop, retained);
        assert_eq!(fitting.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_admit_a_jsonb_record_inside_a_named_array_key() {
        // Arrange
        let record = RecordValue::anonymous(vec![(
            Value::Json(serde_json::Value::Array(vec![
                serde_json::Value::Bool(true);
                64
            ])),
            DataType::Jsonb,
        )]);
        let exact = RecordKey::allocation_bound(&record) + RecordKey::owner_bytes();
        let array = Value::Array(
            crate::types::SqlArray::from_elements(vec![Value::Typed(TypedValue::Record(record))])
                .expect("one record array element"),
        );
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: exact - 1,
                ..crate::config::CassieRuntimeLimits::default()
            },
            std::time::Instant::now(),
        );

        // Act
        let result = scalar_key(&array, &controls);

        // Assert
        assert!(result.is_err());
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_preserve_timestamp_shaped_text_in_distinct_keys() {
        // Arrange
        let first = Value::from("2024-01-01T12:00:00Z");
        let second = Value::from("2024-01-01T12:00:00.000000Z");
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits::default(),
            std::time::Instant::now(),
        );

        // Act
        let first = scalar_key(&first, &controls).expect("first text key");
        let second = scalar_key(&second, &controls).expect("second text key");

        // Assert
        assert_ne!(first, second);
    }
}
