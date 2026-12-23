//! The joined row a chain hands to the phases after `WHERE`.
//!
//! The chain has already applied every `WHERE` term to its relations, so later
//! phases read only the fields of the projection, grouping, `HAVING` and
//! ordering. Each output row keeps those fields' entries, types and qualified
//! aliases exactly as a whole joined row would, and drops the rest.

use std::mem::size_of;

use crate::executor::batch::RowCombiner;
use crate::planner::logical::LogicalPlan;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

use super::projection::{after_filter_fields, qualified_field};
use super::{Chain, QueryError, SourceExecutionEnv};

/// The `(relation, stored field)` pairs a joined row keeps, in plan order.
pub(super) struct ChainOutput {
    pub(super) fields: Vec<(usize, String)>,
    _memory: QueryMemoryReservation,
}

impl ChainOutput {
    /// A terminal-only traversal combines a one-row slice.
    pub(super) fn rebase_to_terminal(&mut self, terminal: usize) -> bool {
        if self.fields.is_empty() || self.fields.iter().any(|(at, _)| *at != terminal) {
            return false;
        }
        for (at, _) in &mut self.fields {
            *at = 0;
        }
        true
    }
}

impl Chain<'_> {
    /// The fields later phases read, or `None` to keep whole joined rows.
    pub(super) fn output_fields(
        &self,
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
    ) -> Result<Option<ChainOutput>, QueryError> {
        let relations: Vec<_> = std::iter::once(&self.first)
            .chain(self.probes.iter().map(|probe| &probe.relation))
            .collect();
        let mut fields = Vec::new();
        let mut require = |column: &str| {
            let Some((qualifier, key)) = qualified_field(env, column)? else {
                return Ok(false);
            };
            let Some(position) = relations
                .iter()
                .position(|relation| relation.qualifier == qualifier)
            else {
                return Ok(false);
            };
            let Some(field) = relations[position].schema.field(&key) else {
                return Ok(false);
            };
            if !fields
                .iter()
                .any(|(at, name)| *at == position && *name == field.name)
            {
                fields.push((position, field.name.clone()));
            }
            Ok(true)
        };
        if !after_filter_fields(plan, &mut require)? {
            return Ok(None);
        }
        let bytes = fields.iter().try_fold(
            mul(fields.len(), size_of::<(usize, String)>())?,
            |bytes, (_, name)| add(bytes, name.len()),
        )?;
        let memory = env.controls.reserve_query_memory(bytes)?;
        Ok(Some(ChainOutput {
            fields,
            _memory: memory,
        }))
    }
}

/// Builds the joined rows, one row per relation in chain order.
pub(super) fn combiner(output: Option<&ChainOutput>) -> RowCombiner {
    output.map_or_else(RowCombiner::new, |output| {
        RowCombiner::keeping(output.fields.clone())
    })
}
