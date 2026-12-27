//! Finite, checked `generate_series` state; advancement allocates no expanded relation.
use super::{BatchRow, QueryError, SourceExecution, SourceExecutionEnv, Value};
use crate::sql::ast::{FunctionCall, QuerySource};
use crate::sql::series_signature::{self, Kind};
use crate::types::extended::{
    numeric::Numeric,
    temporal::{self, zone::Zone, Interval},
};
use crate::types::{typed::TypedValue, ColumnName, DataType};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use std::cmp::Ordering;
use std::mem::size_of;
use std::sync::Arc;

enum State {
    Empty,
    Integer {
        current: Option<i64>,
        stop: i64,
        step: i64,
        int4: bool,
    },
    Decimal {
        current: Numeric,
        stop: Numeric,
        step: Numeric,
    },
    Calendar {
        current: i64,
        stop: i64,
        step: Interval,
        zone: Option<Zone>,
    },
}

pub(super) struct Cursor {
    state: State,
    names: Vec<ColumnName>,
    types: Arc<Vec<DataType>>,
    position: i64,
    _memory: QueryMemoryReservation,
}

impl Cursor {
    pub(super) fn open(
        env: &SourceExecutionEnv<'_>,
        function: &FunctionCall,
        ordinal: bool,
        outer: Option<&BatchRow>,
        ctes: &super::CteContext,
    ) -> Result<Self, QueryError> {
        env.controls.check_interruption()?;
        let schema = crate::types::Schema { fields: Vec::new() };
        let signature = series_signature::resolve(function, |argument| {
            crate::sql::binder::infer_expr_type(argument, &schema, env.user_functions, &[])
        })?;
        let mut memory = env.controls.reserve_query_memory(add(
            size_of::<Self>(),
            mul(function.args.len(), size_of::<Value>())?,
        )?)?;
        let empty = BatchRow::from_projected_values(Vec::new());
        let row = outer.unwrap_or(&empty);
        let mut arguments = Vec::with_capacity(function.args.len());
        for expression in &function.args {
            env.controls.check_interruption()?;
            let _scratch =
                env.controls
                    .reserve_query_memory(super::source_set_function::argument_scratch(
                        expression, env.params, row,
                    )?)?;
            let evaluation = super::filter::EvaluationMemory::new(env.controls)?;
            let value = super::source_set_function::argument_value(
                env,
                expression,
                row,
                ctes,
                &evaluation,
            )?;
            memory.try_grow(value_clone_bytes(&value)?)?;
            arguments.push(value);
        }
        let state = if arguments.iter().any(Value::is_null) {
            State::Empty
        } else {
            Self::state(env, signature.kind, &arguments, &mut memory)?
        };
        let mut types = vec![signature.output];
        if ordinal {
            types.push(DataType::BigInt);
        }
        let names = (0..types.len())
            .map(|index| crate::sql::table_sources::physical_name(index).into())
            .collect::<Vec<ColumnName>>();
        for name in &names {
            memory.try_grow(add(
                ColumnName::text_bytes(name.len()),
                size_of::<ColumnName>() + size_of::<DataType>(),
            )?)?;
        }
        Ok(Self {
            state,
            names,
            types: Arc::new(types),
            position: 0,
            _memory: memory,
        })
    }

    fn state(
        env: &SourceExecutionEnv<'_>,
        kind: Kind,
        args: &[Value],
        memory: &mut QueryMemoryReservation,
    ) -> Result<State, QueryError> {
        match kind {
            Kind::Int4 | Kind::Int8 => Self::integer_state(kind, args),
            Kind::Numeric => Self::decimal_state(args, memory),
            Kind::Timestamp | Kind::TimestampTz => Self::calendar_state(env, kind, args, memory),
        }
    }

    fn integer_state(kind: Kind, args: &[Value]) -> Result<State, QueryError> {
        let integer = |index: usize| -> Result<i64, QueryError> {
            match args.get(index) {
                Some(Value::Int64(value)) => Ok(*value),
                _ => Err(series_signature::undefined().into()),
            }
        };
        let start = integer(0)?;
        let finish = integer(1)?;
        let step = if args.len() == 3 { integer(2)? } else { 1 };
        if step == 0 {
            return Err(invalid("step size cannot equal zero"));
        }
        Ok(State::Integer {
            current: Some(start),
            stop: finish,
            step,
            int4: kind == Kind::Int4,
        })
    }

    fn decimal_state(
        args: &[Value],
        memory: &mut QueryMemoryReservation,
    ) -> Result<State, QueryError> {
        let number = |index: usize| match args.get(index) {
            Some(Value::Typed(TypedValue::Numeric(value))) => Ok(value),
            _ => Err(QueryError::from(series_signature::undefined())),
        };
        let start = number(0)?;
        let finish = number(1)?;
        let one = Numeric::from_i128(1);
        let step = if args.len() == 3 { number(2)? } else { &one };
        if !matches!(
            (start, finish, step),
            (
                Numeric::Finite { .. },
                Numeric::Finite { .. },
                Numeric::Finite { .. }
            )
        ) {
            return Err(invalid(
                "generate_series does not accept NaN or infinite numeric arguments",
            ));
        }
        if step.is_zero() {
            return Err(invalid("step size cannot equal zero"));
        }
        let scale = [start, finish, step]
            .iter()
            .filter_map(|value| value.scale())
            .max()
            .unwrap_or(0);
        let mut scratch = 1024;
        for number in [start, finish, step] {
            if let Numeric::Finite {
                mantissa,
                scale: own,
            } = number
            {
                let bits = mantissa
                    .bits()
                    .saturating_add(u64::from(scale - own) * 4)
                    .saturating_add(8);
                scratch = add(
                    scratch,
                    usize::try_from(bits.div_ceil(8)).map_err(|_| {
                        cassie_runtime::CassieError::ResourceLimit(
                            "series numeric scratch overflow".into(),
                        )
                    })?,
                )?;
            }
        }
        memory.try_grow(mul(scratch, 16)?)?;
        Ok(State::Decimal {
            current: start.clone(),
            stop: finish.clone(),
            step: step.clone(),
        })
    }

    fn calendar_state(
        env: &SourceExecutionEnv<'_>,
        kind: Kind,
        args: &[Value],
        memory: &mut QueryMemoryReservation,
    ) -> Result<State, QueryError> {
        let session = super::filter::temporal::session_of(Some(env.controls));
        let zoned = kind == Kind::TimestampTz;
        let timestamp = |value: &Value| -> Result<i64, QueryError> {
            match value {
                Value::Typed(TypedValue::Timestamp(value) | TypedValue::TimestampTz(value)) => {
                    Ok(*value)
                }
                Value::String(text) => if zoned {
                    temporal::parse_timestamptz(text, &session, None)
                } else {
                    temporal::parse_timestamp(text, &session, None)
                }
                .map_err(type_error),
                _ => Err(series_signature::undefined().into()),
            }
        };
        let start = timestamp(&args[0])?;
        let finish = timestamp(&args[1])?;
        let step = match &args[2] {
            Value::Typed(TypedValue::Interval(value)) => *value,
            Value::String(text) => {
                temporal::parse_interval(text, -1, &session).map_err(type_error)?
            }
            _ => return Err(series_signature::undefined().into()),
        };
        if step.is_infinite() {
            return Err(invalid("step size cannot be infinite"));
        }
        if step.order_key() == 0 {
            return Err(invalid("step size cannot equal zero"));
        }
        if [start, finish]
            .iter()
            .any(|value| matches!(*value, i64::MIN | i64::MAX))
        {
            return Err(cassie_runtime::CassieError::Unsupported(
                "infinite timestamp bounds are outside the selected finite generate_series profile"
                    .into(),
            )
            .into());
        }
        let zone = if zoned {
            if let Some(Value::String(name)) = args.get(3) {
                memory.try_grow(name.len())?;
                Some(
                    temporal::zone::lookup_zone(name)
                        .ok_or_else(|| invalid("time zone not recognized"))?,
                )
            } else {
                memory.try_grow(session.zone.name().len())?;
                Some(session.zone.clone())
            }
        } else {
            None
        };
        Ok(State::Calendar {
            current: start,
            stop: finish,
            step,
            zone,
        })
    }

    /// The next row with a lease of its own.
    pub(super) fn next(
        &mut self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<Option<BatchRow>, QueryError> {
        env.controls.check_interruption()?;
        let lease = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();
        let memory = env
            .controls
            .reserve_query_memory(add(self.row_bytes()?, lease)?)?;
        Ok(self
            .next_row()?
            .map(|row| row.with_query_memory(Some(Arc::new(memory)))))
    }

    /// What the next row holds beside the names and types every row shares.
    fn row_bytes(&self) -> Result<usize, QueryError> {
        let heap = match &self.state {
            State::Decimal {
                current: Numeric::Finite { mantissa, .. },
                ..
            } => usize::try_from(mantissa.bits().div_ceil(8)).unwrap_or(usize::MAX),
            _ => 0,
        };
        let slots = mul(self.names.len(), size_of::<(ColumnName, Value)>())?;
        Ok(add(size_of::<BatchRow>(), add(slots, heap)?)?)
    }

    fn next_row(&mut self) -> Result<Option<BatchRow>, QueryError> {
        let Some(value) = self.state.next()? else {
            return Ok(None);
        };
        self.position = self.position.checked_add(1).ok_or_else(|| {
            cassie_runtime::CassieError::ResourceLimit("generate_series ordinality overflow".into())
        })?;
        let cells = [value, Value::Int64(self.position)];
        let mut values = Vec::with_capacity(self.names.len());
        values.extend(self.names.iter().cloned().zip(cells));
        #[cfg(test)]
        super::source_set_function::probe::after_row();
        Ok(Some(
            BatchRow::from_projected_values(values)
                .with_optional_data_types(Some(Arc::clone(&self.types))),
        ))
    }
}

impl State {
    fn next(&mut self) -> Result<Option<Value>, QueryError> {
        match self {
            Self::Empty => Ok(None),
            Self::Integer {
                current,
                stop,
                step,
                int4,
            } => {
                let Some(value) = *current else {
                    return Ok(None);
                };
                if (*step > 0 && value > *stop) || (*step < 0 && value < *stop) {
                    return Ok(None);
                }
                *current = value
                    .checked_add(*step)
                    .filter(|next| !*int4 || i32::try_from(*next).is_ok());
                Ok(Some(Value::Int64(value)))
            }
            Self::Decimal {
                current,
                stop,
                step,
            } => {
                let ascending = step.signum() == Some(1);
                let order = current.compare(stop);
                if (ascending && order == Ordering::Greater)
                    || (!ascending && order == Ordering::Less)
                {
                    return Ok(None);
                }
                let output = current.clone().check_format().map_err(type_error)?;
                let (
                    Numeric::Finite {
                        mantissa: left,
                        scale: left_scale,
                    },
                    Numeric::Finite {
                        mantissa: right,
                        scale: right_scale,
                    },
                ) = (&*current, &*step)
                else {
                    unreachable!("finite numeric series state")
                };
                let scale = (*left_scale).max(*right_scale);
                // The un-emitted successor may exceed the on-wire NUMERIC format.
                *current = Numeric::finite(
                    Numeric::rescaled_mantissa(left, *left_scale, scale)
                        + Numeric::rescaled_mantissa(right, *right_scale, scale),
                    scale,
                );
                Ok(Some(Value::Typed(TypedValue::Numeric(output))))
            }
            Self::Calendar {
                current,
                stop,
                step,
                zone,
            } => {
                let ascending = step.order_key() > 0;
                if (ascending && *current > *stop) || (!ascending && *current < *stop) {
                    return Ok(None);
                }
                let value = *current;
                // PostgreSQL advances before publishing even the final valid row.
                *current = temporal::ops::timestamp_plus_interval(value, step, zone.as_ref())
                    .map_err(type_error)?;
                Ok(Some(Value::Typed(if zone.is_some() {
                    TypedValue::TimestampTz(value)
                } else {
                    TypedValue::Timestamp(value)
                })))
            }
        }
    }
}

/// Counts the rows of a series as they are produced.
pub(super) fn try_execute_count(
    env: &SourceExecutionEnv<'_>,
    plan: &super::LogicalPlan,
    ctes: &super::CteContext,
    outer: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let mut source = &plan.source;
    while let QuerySource::Aliased { source: inner, .. } = source {
        source = inner;
    }
    let QuerySource::TableFunction { function, .. } = source else {
        return Ok(None);
    };
    if !crate::sql::table_sources::is_series(&function.name) {
        return Ok(None);
    }
    let Some(output_name) = super::source_graph_table::bare_count_output_name(plan) else {
        return Ok(None);
    };
    let mut cursor = Cursor::open(env, function, false, outer, ctes)?;
    let mut count = 0;
    let mut lane = 0;
    while cursor.state.next()?.is_some() {
        env.controls.check_interruption_at(lane)?;
        lane = lane.wrapping_add(1);
        count += 1;
    }
    super::source_graph_table::count_row(env, output_name, count).map(|row| Some(vec![row]))
}

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    function: &FunctionCall,
    ordinal: bool,
    outer: Option<&BatchRow>,
    budget: Option<usize>,
    ctes: &super::CteContext,
) -> SourceExecution {
    if budget == Some(0) {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut cursor = Cursor::open(env, function, ordinal, outer, ctes)?;
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut memory = env.controls.reserve_query_memory(0)?;
    for lane in 0..budget.unwrap_or(usize::MAX) {
        env.controls.check_interruption_at(lane)?;
        memory.try_grow(cursor.row_bytes()?)?;
        let Some(row) = cursor.next_row()? else {
            break;
        };
        if batch.len() == super::batch::DEFAULT_BATCH_SIZE {
            batches.push(std::mem::take(&mut batch));
        }
        batch.push(row);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    super::batch::settle(env.controls, &mut batches, Some(memory))?;
    Ok((batches, Vec::new()))
}

fn invalid(message: &str) -> QueryError {
    QueryError::Cassie(cassie_runtime::DiagnosticError::new("22023", message).into())
}
fn type_error(error: crate::types::extended::TypeInputError) -> QueryError {
    QueryError::Cassie(error.into())
}
