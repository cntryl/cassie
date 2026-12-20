//! The joined row a chain hands to the phases after `WHERE`.
//!
//! The chain has already applied every `WHERE` term to its relations, so later
//! phases read only the fields of the projection, grouping, `HAVING` and
//! ordering. Each output row keeps those fields' entries, types and qualified
//! aliases exactly as [`combine_all`] would, and drops the rest.

use std::mem::size_of;

use crate::executor::batch::OperatorMemory;
use crate::planner::logical::LogicalPlan;
use crate::types::DataType;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

use super::projection::{after_filter_fields, qualified_field};
use super::{combine_all, BatchRow, Chain, QueryError, SourceExecutionEnv};

/// The `(relation, stored field)` pairs a joined row keeps, in plan order.
pub(super) struct ChainOutput {
    pub(super) fields: Vec<(usize, String)>,
    _memory: QueryMemoryReservation,
}

impl ChainOutput {
    /// A terminal-only traversal passes a one-row slice to `combine_output`.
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

/// One joined row from `rows`, one per relation in chain order.
pub(super) fn combine_output(
    rows: &[&BatchRow],
    output: Option<&ChainOutput>,
) -> Result<BatchRow, QueryError> {
    let Some(output) = output else {
        return combine_all(rows);
    };
    let typed = rows.iter().any(|row| !row.data_types().is_empty());
    let mut values = Vec::with_capacity(output.fields.len());
    let mut entry_types = Vec::with_capacity(if typed { output.fields.len() } else { 0 });
    let mut aliases = Vec::new();
    for (position, name) in &output.fields {
        let row = rows
            .get(*position)
            .ok_or_else(|| QueryError::General("join chain output row is missing".to_owned()))?;
        let Some(index) = row.entries().iter().position(|(entry, _)| entry == name) else {
            continue;
        };
        let at = values.len();
        values.push(row.entries()[index].clone());
        if typed {
            entry_types.push(
                row.data_types()
                    .get(index)
                    .cloned()
                    .unwrap_or(DataType::Null),
            );
        }
        aliases.extend(
            row.aliases()
                .iter()
                .filter(|(_, aliased)| *aliased == index)
                .map(|(alias, _)| (alias.clone(), at)),
        );
    }
    let mut operator_memory = None;
    for (position, row) in rows.iter().enumerate() {
        operator_memory = if position == 0 {
            row.operator_memory()
        } else {
            OperatorMemory::merge(operator_memory, row.operator_memory())?
        };
    }
    Ok(BatchRow::with_aliases(values, aliases)
        .with_optional_data_types(typed.then(|| entry_types.into()))
        .with_operator_memory(operator_memory))
}
