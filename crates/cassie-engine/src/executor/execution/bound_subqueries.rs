//! The plans of a statement's correlated subqueries.
//!
//! A subquery runs once for each outer row, and binding it can take longer
//! than running it. Its plan depends on its text, on the relations around it
//! and on the names of the outer columns, but not on their values.

use std::cell::RefCell;
use std::collections::HashSet;

use cassie_runtime::controls::QueryMemoryReservation;

use super::exists_keys::is_written_as;
use super::{ExistsResolutionContext, LogicalPlan};
use crate::sql::ast::ParsedStatement;

/// A subquery that has the results of another one in its text differs for
/// every outer row, so nothing kept for it is used again.
const MOST_PLANS: usize = 64;

#[derive(Default)]
pub(super) struct BoundSubqueries(RefCell<Vec<Bound>>);

struct Bound {
    /// The subquery's syntax tree in text.
    subquery: String,
    outer_fields: HashSet<String>,
    plan: LogicalPlan,
    _memory: Vec<QueryMemoryReservation>,
}

impl BoundSubqueries {
    pub(super) fn find(
        &self,
        subquery: &ParsedStatement,
        outer_fields: &HashSet<String>,
    ) -> Option<LogicalPlan> {
        self.0
            .borrow()
            .iter()
            .find(|bound| {
                bound.outer_fields == *outer_fields && is_written_as(subquery, &bound.subquery)
            })
            .map(|bound| bound.plan.clone())
    }

    /// Keeps `plan` for the next outer row if there is memory for it. The
    /// memory of `outer_fields` is `fields_memory`.
    pub(super) fn keep(
        &self,
        context: &ExistsResolutionContext<'_>,
        subquery: &ParsedStatement,
        (outer_fields, fields_memory): (HashSet<String>, Option<QueryMemoryReservation>),
        plan: &LogicalPlan,
    ) {
        if self.0.borrow().len() == MOST_PLANS {
            return;
        }
        let Ok(plan_memory) = super::exists_projection::reserve_clone(plan, context) else {
            return;
        };
        let text = format!("{subquery:?}");
        let Ok(text_memory) = context.controls.reserve_query_memory(text.capacity()) else {
            return;
        };
        let mut memory = vec![plan_memory, text_memory];
        memory.extend(fields_memory);
        self.0.borrow_mut().push(Bound {
            subquery: text,
            outer_fields,
            plan: plan.clone(),
            _memory: memory,
        });
    }
}
