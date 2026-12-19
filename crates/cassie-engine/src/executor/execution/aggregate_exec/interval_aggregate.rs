//! Engine adapter that folds `sum(interval)` and `avg(interval)` into accumulator state.

use super::retained_change::RetainedChange;
use super::state::AggregateAccumulator;
use super::QueryError;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;
use cassie_executor::aggregate::interval::IntervalAggregate;

/// Folds an interval input; `None` leaves other inputs to the numeric path.
pub(super) fn update(
    accumulator: &mut AggregateAccumulator,
    value: &Value,
) -> Option<Result<RetainedChange, QueryError>> {
    if let AggregateAccumulator::Interval(state) = accumulator {
        return Some(match value {
            Value::Null => Ok(RetainedChange::default()),
            Value::Typed(TypedValue::Interval(interval)) => state
                .add(interval)
                .map(|()| RetainedChange::default())
                .map_err(QueryError::from),
            _ => Err(QueryError::General(
                "function sum(interval) cannot mix input types".into(),
            )),
        });
    }
    let Value::Typed(TypedValue::Interval(interval)) = value else {
        return None;
    };
    let average = match accumulator {
        AggregateAccumulator::Sum { seen: false, .. } => false,
        AggregateAccumulator::Avg { count: 0, .. } => true,
        _ => return None,
    };
    let mut state = IntervalAggregate::new(average);
    if let Err(error) = state.add(interval) {
        return Some(Err(QueryError::from(error)));
    }
    *accumulator = AggregateAccumulator::Interval(state);
    Some(Ok(RetainedChange::default()))
}
