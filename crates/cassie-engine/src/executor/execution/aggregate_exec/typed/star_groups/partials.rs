//! Complete grouped input feeds compatible consumers over the retained keys.
use super::super::star::partials::Plan;
use super::{
    check_controls, check_lane_controls, missing_column, Batch, Cell, Fold, Group, Input,
    QueryError, SourceExecutionEnv, StarJoin, State, TypedBatch, Value,
};
use crate::runtime::finished_inputs::partials::{Group as Partial, MAX_GROUPS};

pub(super) struct Candidate<'a> {
    plan: Plan<'a>,
    sum: usize,
    count: Option<usize>,
    producer: bool,
}

fn inputs(inputs: &[Input]) -> Option<(usize, Option<usize>)> {
    let mut sum = None;
    let mut count = None;
    for (index, input) in inputs.iter().enumerate() {
        if input.expression.is_some() || input.filter.is_some() {
            return None;
        }
        if !input.grouping {
            match (&input.template, &input.column) {
                (State::Sum { .. }, Some(_)) if sum.is_none() => sum = Some(index),
                (State::Count(_), None) if count.is_none() => count = Some(index),
                _ => return None,
            }
        }
    }
    Some((sum?, count))
}

impl<'a> Candidate<'a> {
    pub(super) fn prepare(
        env: &SourceExecutionEnv<'_>,
        join: &'a StarJoin,
        fold: &Fold<'a>,
    ) -> Result<Option<Self>, QueryError> {
        let runtime = &env.cassie.runtime;
        if !runtime.finished_inputs.partials.enabled()
            // One retained partial can represent multiple detail inputs.
            || env.controls.pauses_aggregate_input()
            || !runtime.can_retain_inputs(env.controls)
            || runtime.execution_result_cache_enabled()
        {
            return Ok(None);
        }
        let producer = fold.keys.len() == 2;
        let Some((sum, count)) = inputs(fold.inputs) else {
            return Ok(None);
        };
        if producer && (fold.total.is_some() || count.is_none()) {
            return Ok(None);
        }
        let measure = fold.inputs[sum].column.as_deref().expect("direct sum");
        Ok(
            Plan::prepare(env, join, fold.keys, measure)?.map(|plan| Self {
                plan,
                sum,
                count,
                producer,
            }),
        )
    }

    pub(super) fn replay(
        &self,
        env: &SourceExecutionEnv<'_>,
        fold: &mut Fold<'_>,
    ) -> Result<Option<usize>, QueryError> {
        if self.producer {
            return Ok(None);
        }
        let cache = &env.cassie.runtime.finished_inputs.partials;
        let Some(view) = cache.lookup(self.plan.identity, env.controls) else {
            return Ok(None);
        };
        check_controls(env.controls)?;
        let mut rows = 0;
        let served = self.plan.replay(env, &view, |batch| {
            let key = batch
                .column_index(&fold.keys[0])
                .ok_or_else(missing_column)?;
            for lane in 0..batch.len() {
                check_lane_controls(env.controls, lane)?;
                let slot = fold.group_slot(&[key], batch, lane)?;
                let group = fold.groups.record_mut(slot).ok_or_else(missing_column)?;
                // A surviving dimension is appended to these four columns by
                // the ordinary inner join. Carry the detail count separately.
                let sum = batch.cell(2, lane)?;
                let Cell::Integer(count) = batch.cell(3, lane)? else {
                    return Err(missing_column());
                };
                self.merge(&mut group.states, sum, count)?;
                if let Some(total) = &mut fold.total {
                    self.merge(total, sum, count)?;
                }
                env.controls.aggregate_input_retained()?;
            }
            rows += batch.len();
            Ok(())
        })?;
        if served {
            check_controls(env.controls)?;
            cache.record_hit();
        }
        Ok(served.then_some(rows))
    }

    fn merge(&self, states: &mut [State], sum: Cell<'_>, count: i64) -> Result<(), QueryError> {
        states[self.sum].update(sum)?;
        if let Some(index) = self.count {
            let State::Count(value) = &mut states[index] else {
                return Err(missing_column());
            };
            *value = value
                .checked_add(count)
                .ok_or_else(super::super::count_overflow)?;
        }
        Ok(())
    }

    fn partial(&self, group: &Group) -> Option<Partial> {
        let [attribute, key] = group.values.as_slice() else {
            return None;
        };
        let State::Count(count) = &group.states[self.count?] else {
            return None;
        };
        let State::Sum { sum, seen } = &group.states[self.sum] else {
            return None;
        };
        let total = if *seen {
            let Value::Int64(value) = sum.clone().finish_value().ok()? else {
                return None;
            };
            Some(value)
        } else {
            None
        };
        Some(Partial {
            attribute: integer(attribute).ok()?,
            key: integer(key).ok()?,
            count: *count,
            sum: total,
        })
    }

    /// Wait for mandatory output admission before claiming optional shared bytes.
    pub(super) fn finish(
        &self,
        env: &SourceExecutionEnv<'_>,
        fold: Fold<'a>,
        finish: impl FnOnce(Fold<'a>) -> Result<Vec<Batch>, QueryError>,
    ) -> Result<Vec<Batch>, QueryError> {
        let n = fold.groups.len();
        if !self.producer || !(1..=MAX_GROUPS).contains(&n) {
            return finish(fold);
        }
        let mut rows = [Partial::default(); MAX_GROUPS];
        let mut complete = true;
        for (lane, group) in fold.groups.values().enumerate() {
            check_lane_controls(env.controls, lane)?;
            let Some(row) = self.partial(group) else {
                complete = false;
                break;
            };
            rows[lane] = row;
        }
        let result = finish(fold)?;
        if complete {
            let cache = &env.cassie.runtime.finished_inputs;
            check_controls(env.controls)?;
            if let Some(capture) =
                cache.capture_groups(self.plan.identity, &rows[..n], env.controls)
            {
                check_controls(env.controls)?;
                cache
                    .partials
                    .publish(capture, &env.cassie.runtime, env.controls);
            }
        }
        Ok(result)
    }
}

fn integer(value: &Value) -> Result<Option<i32>, ()> {
    match value {
        Value::Null => Ok(None),
        Value::Int64(n) => i32::try_from(*n).map(Some).map_err(|_| ()),
        _ => Err(()),
    }
}
