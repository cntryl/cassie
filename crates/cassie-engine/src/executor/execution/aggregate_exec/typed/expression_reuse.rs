//! Per-batch, demand-driven aggregate expression reuse.
use std::collections::HashMap;
use std::mem::size_of;

use crate::executor::typed_batch::{Cell, TypedBatch};
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::Expr;

use super::{QueryError, Spec};

/// Demand-driven values shared by eligible expression nodes for one input batch.
/// Each lane array uses the source batch's position domain, including when a
/// spec evaluates through its own filtered view.
pub(super) struct ExpressionReuse {
    pub(super) ids: HashMap<String, usize>,
    pub(super) values: Vec<Vec<Option<Cell<'static>>>>,
    memory: Option<crate::runtime::QueryMemoryReservation>,
}

impl ExpressionReuse {
    pub(super) fn new(
        batch: &TypedBatch,
        specs: &[Spec],
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        if controls.pauses_aggregate_input() {
            return Ok(None);
        }
        let mut source_len = 0_usize;
        for lane in 0..batch.len() {
            source_len = source_len.max(batch.position(lane)?.saturating_add(1));
        }
        if source_len == 0 {
            return Ok(None);
        }

        let mut node_count = 0_usize;
        let mut plan_bytes = 0_usize;
        for spec in specs {
            if spec.distinct.is_none() {
                if let Some(expression) = &spec.expression {
                    if !Self::plan_cost(expression, &mut node_count, &mut plan_bytes) {
                        return Ok(None);
                    }
                }
            }
        }
        if node_count < 2 {
            return Ok(None);
        }
        let Some(worst_case_values) = node_count
            .checked_mul(source_len)
            .and_then(|slots| slots.checked_mul(size_of::<Option<Cell<'static>>>())))
        else {
            return Ok(None);
        };
        let Some(worst_case_headers) =
            node_count.checked_mul(size_of::<Vec<Option<Cell<'static>>>>())
        else {
            return Ok(None);
        };
        let Some(admitted_bytes) = plan_bytes
            .checked_add(worst_case_values)
            .and_then(|bytes| bytes.checked_add(worst_case_headers))
        else {
            return Ok(None);
        };
        let Ok(mut memory) = controls.reserve_query_memory(admitted_bytes) else {
            return Ok(None);
        };

        let mut ids = HashMap::<String, usize>::new();
        if ids.try_reserve(node_count).is_err() {
            return Ok(None);
        }
        for spec in specs {
            if spec.distinct.is_none() {
                if let Some(expression) = &spec.expression {
                    if !Self::collect_keys(expression, &mut ids) {
                        return Ok(None);
                    }
                }
            }
        }
        ids.retain(|_, count| *count > 1);
        let mut shared_nodes = 0_usize;
        for id in ids.values_mut() {
            *id = shared_nodes;
            shared_nodes = shared_nodes.saturating_add(1);
        }
        if shared_nodes == 0 {
            return Ok(None);
        }

        let Some(value_bytes) = shared_nodes
            .checked_mul(source_len)
            .and_then(|slots| slots.checked_mul(size_of::<Option<Cell<'static>>>())))
        else {
            return Ok(None);
        };
        let Some(retained_bytes) = plan_bytes
            .checked_add(value_bytes)
            .and_then(|bytes| {
                shared_nodes
                    .checked_mul(size_of::<Vec<Option<Cell<'static>>>>())
                    .and_then(|headers| bytes.checked_add(headers))
            })
        else {
            return Ok(None);
        };

        let mut values = Vec::new();
        if values.try_reserve_exact(shared_nodes).is_err() {
            return Ok(None);
        }
        for _ in 0..shared_nodes {
            let mut lanes = Vec::new();
            if lanes.try_reserve_exact(source_len).is_err() {
                return Ok(None);
            }
            lanes.resize(source_len, None);
            values.push(lanes);
        }
        memory.shrink_to(retained_bytes);
        Ok(Some(Self {
            ids,
            values,
            memory: Some(memory),
        }))
    }

    fn plan_cost(expression: &Expr, node_count: &mut usize, plan_bytes: &mut usize) -> bool {
        if TypedBatch::has_reusable_expression_shape(expression) {
            let Some(key_bytes) = TypedBatch::reusable_expression_key_len(expression) else {
                return false;
            };
            let Some(entry_bytes) = key_bytes
                .checked_add(size_of::<(String, usize)>())
                .and_then(|bytes| bytes.checked_add(96))
            else {
                return false;
            };
            let Some(next_nodes) = node_count.checked_add(1) else {
                return false;
            };
            let Some(next_bytes) = plan_bytes.checked_add(entry_bytes) else {
                return false;
            };
            *node_count = next_nodes;
            *plan_bytes = next_bytes;
        }
        let mut valid = true;
        expression.for_each_child(|child| {
            if valid {
                valid = Self::plan_cost(child, node_count, plan_bytes);
            }
        });
        valid
    }

    fn collect_keys(expression: &Expr, ids: &mut HashMap<String, usize>) -> bool {
        if TypedBatch::has_reusable_expression_shape(expression) {
            let Some(key) = TypedBatch::reusable_expression_key(expression) else {
                return false;
            };
            let count = ids.entry(key).or_default();
            *count = count.saturating_add(1);
        }
        let mut valid = true;
        expression.for_each_child(|child| {
            if valid {
                valid = Self::collect_keys(child, ids);
            }
        });
        valid
    }

    pub(super) fn contains_shared_node(&self, expression: &Expr) -> Result<bool, ()> {
        if TypedBatch::has_reusable_expression_shape(expression) {
            let key = TypedBatch::reusable_expression_key(expression).ok_or(())?;
            if self.ids.contains_key(&key) {
                return Ok(true);
            }
        }
        let mut found = false;
        let mut valid = true;
        expression.for_each_child(|child| {
            if !found && valid {
                match self.contains_shared_node(child) {
                    Ok(contains) => found = contains,
                    Err(()) => valid = false,
                }
            }
        });
        if valid { Ok(found) } else { Err(()) }
    }

    pub(super) fn disable(&mut self) {
        self.ids = HashMap::new();
        self.values = Vec::new();
        drop(self.memory.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use crate::types::{DataType, Value};
    use std::time::Instant;

    fn specs() -> Vec<Spec> {
        let expression = crate::sql::parse_expression("n + 1").expect("expression");
        (0..2)
            .map(|_| Spec {
                column: None,
                name: "sum".to_owned(),
                state: super::super::State::new("sum").expect("SUM state"),
                merge_safe: false,
                distinct: None,
                filter: None,
                expression: Some(expression.clone()),
            })
            .collect()
    }

    fn batch() -> TypedBatch {
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits::default(),
            Instant::now(),
        );
        TypedBatch::from_columns(
            &controls,
            &[("n".to_owned(), DataType::BigInt)],
            &[vec![Value::Int64(2)]],
            1,
            None,
        )
        .expect("typed input")
    }

    #[test]
    fn should_decline_reuse_when_optional_scratch_exceeds_the_query_budget() {
        // Arrange
        let batch = batch();
        let limits = CassieRuntimeLimits {
            query_memory_budget_bytes: 1,
            ..CassieRuntimeLimits::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let specs = specs();

        // Act
        let reuse = ExpressionReuse::new(&batch, &specs, &controls).expect("batch position");

        // Assert
        assert!(reuse.is_none());
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_allocate_empty_slots_for_the_shared_expression_nodes() {
        // Arrange
        let batch = batch();
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits::default(),
            Instant::now(),
        );
        let specs = specs();

        // Act
        let reuse = ExpressionReuse::new(&batch, &specs, &controls)
            .expect("batch position")
            .expect("admitted repeated expression");

        // Assert
        assert_eq!(reuse.ids.len(), 1);
        assert_eq!(reuse.values.len(), 1);
        assert!(reuse.values[0].iter().all(Option::is_none));
        drop(reuse);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_release_admitted_reuse_scratch_when_disabled() {
        // Arrange
        let batch = batch();
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits::default(),
            Instant::now(),
        );
        let specs = specs();
        let mut reuse = ExpressionReuse::new(&batch, &specs, &controls)
            .expect("batch position")
            .expect("admitted repeated expression");
        assert!(controls.current_query_memory_bytes() > 0);

        // Act
        reuse.disable();

        // Assert
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
