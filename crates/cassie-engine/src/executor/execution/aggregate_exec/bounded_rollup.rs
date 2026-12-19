//! Serial grouped COUNT(*) and integer SUM without retaining input rows.

use std::mem::size_of;

use cassie_executor::aggregate::numeric::NumericSum;

use super::{
    aggregate_specs,
    collection_json::{AggregateOutput, OutputRow},
    finish_grouped_output, group_keys, AggregateAccumulator, AggregateExecutionContext, Batch,
    BatchRow, Entry, FunctionCall, GroupValues, KeyedMap, QueryError, SemanticKey, Value,
};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::value_clone_bytes;

pub(in crate::executor::execution) struct IntegerRollupGroups<'context, 'data> {
    groups: KeyedMap<SemanticKey, IntegerRollupGroup>,
    context: &'context AggregateExecutionContext<'data>,
    count: &'data FunctionCall,
    sum: &'data FunctionCall,
}

struct IntegerRollupGroup {
    // KeyedMap admits the backing for these inline states before insertion.
    count: AggregateAccumulator,
    sum: AggregateAccumulator,
    values: GroupValues,
    _signature_memory: QueryMemoryReservation,
}

impl<'context, 'data> IntegerRollupGroups<'context, 'data> {
    pub(in crate::executor::execution) fn new(
        context: &'context AggregateExecutionContext<'data>,
        count: &'data FunctionCall,
        sum: &'data FunctionCall,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            groups: KeyedMap::new(Some(context.controls))?,
            context,
            count,
            sum,
        })
    }

    pub(in crate::executor::execution) fn push(
        &mut self,
        row: &BatchRow,
        amount: Option<i64>,
    ) -> Result<(), QueryError> {
        let controls = self.context.controls;
        controls.check_interruption()?;
        let values = group_keys::group_values(Some(row), self.context)?;
        let (signature_memory, signature) =
            group_keys::group_signature(&values, row, self.context)?;
        let group = match self.groups.entry(signature)? {
            Entry::Occupied(entry) => {
                drop(signature_memory);
                drop(values);
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(IntegerRollupGroup {
                count: AggregateAccumulator::Count { count: 0 },
                sum: AggregateAccumulator::Sum {
                    sum: NumericSum::default(),
                    seen: false,
                },
                values,
                _signature_memory: signature_memory,
            }),
        };
        for (accumulator, function, value) in [
            (&mut group.count, self.count, Value::Int64(1)),
            (
                &mut group.sum,
                self.sum,
                amount.map_or(Value::Null, Value::Int64),
            ),
        ] {
            accumulator.update_values(function, value, None, None)?;
            controls.aggregate_input_retained()?;
            controls.check_interruption()?;
        }
        Ok(())
    }

    pub(in crate::executor::execution) fn finish(self) -> Result<Vec<Batch>, QueryError> {
        let controls = self.context.controls;
        let specs = aggregate_specs(self.context.plan);
        let [first, second] = specs.as_slice() else {
            return Err(QueryError::General(
                "expected COUNT and SUM rollup aggregates".into(),
            ));
        };
        finish_grouped_output(self.groups, None, controls, |group| {
            let IntegerRollupGroup {
                count,
                sum,
                values,
                _signature_memory: signature_memory,
            } = group;
            drop(signature_memory);
            let mut states = [count, sum];
            if !first.function.name.eq_ignore_ascii_case("count") {
                states.swap(0, 1);
            }
            let mut output = OutputRow::new_owned(values, controls)?;
            for (state, spec) in states.into_iter().zip([first, second]) {
                // A total outside i64 can materialize an i128-backed NUMERIC.
                let mut memory = controls.reserve_query_memory(2 * size_of::<i128>())?;
                let value = state.finish()?;
                let bytes = value_clone_bytes(&value)?;
                if bytes > memory.bytes() {
                    return Err(cassie_runtime::CassieError::ResourceLimit(
                        "integer rollup result exceeded its admission".into(),
                    )
                    .into());
                }
                memory.shrink_to(bytes);
                output.append(
                    AggregateOutput::from_owned(value, memory),
                    &spec.output_names,
                )?;
            }
            output.finish_owned()
        })
    }
}
