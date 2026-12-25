//! The rows a mutation returns, projected a few at a time while it writes.
//!
//! A written row holds every column of its table, and `RETURNING` may need one
//! of them. Only the projected row is kept, and each row is charged when it
//! arrives, so the budget stops a statement before its rows fill the memory.

use super::super::super::projection_handoff::ProjectionOutputMemory;
use super::super::{
    batch, command_output, dml_returning_columns, exists_projection, filter, projection, BatchRow,
    DataType, DmlResultContext, Expr, FunctionMeta, HashMap, QueryError, SelectItem,
};
use super::ProjectionSchema;
use crate::executor::batch::Batch;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::QueryResult;

/// The most rows, and the bytes, held before they are projected.
const HELD_ROWS: usize = 64;
const HELD_BYTES: usize = 1024 * 1024;

pub(in super::super) struct ReturningRows<'a> {
    context: DmlResultContext<'a>,
    /// Prepared with the first projection.
    schema: Option<ProjectionSchema>,
    /// Rows can be projected before the statement has written its last row.
    reads_only_its_row: bool,
    /// Volatile calls must observe the session state at this row's write.
    project_each_row: bool,
    held: Vec<BatchRow>,
    held_memory: QueryMemoryReservation,
    projected: Vec<Batch>,
    count: usize,
}

impl<'a> ReturningRows<'a> {
    pub(in super::super) fn new(context: DmlResultContext<'a>) -> Result<Self, QueryError> {
        Ok(Self {
            schema: None,
            reads_only_its_row: !exists_projection::contains(context.returning)
                && !calls_routine(context.returning, context.user_functions),
            project_each_row: context.returning.iter().any(|item| {
                super::super::super::volatile_plan_inspection::item_evaluates_volatile(
                    item,
                    &context.cassie.catalog,
                )
            }),
            held: Vec::new(),
            held_memory: context.controls.reserve_query_memory(0)?,
            projected: Vec::new(),
            count: 0,
            context,
        })
    }

    pub(in super::super) fn context(&self) -> &DmlResultContext<'a> {
        &self.context
    }

    pub(in super::super) fn is_wanted(&self) -> bool {
        !self.context.returning.is_empty()
    }

    /// How many rows the statement returns so far.
    pub(in super::super) fn count(&self) -> usize {
        self.count
    }

    pub(in super::super) fn push(&mut self, row: BatchRow) -> Result<(), QueryError> {
        self.held_memory.try_grow(row.unleased_body_bytes()?)?;
        self.held.push(row);
        self.count += 1;
        if self.reads_only_its_row
            && (self.project_each_row
                || self.held.len() >= HELD_ROWS
                || self.held_memory.bytes() >= HELD_BYTES)
        {
            self.project_held()?;
        }
        Ok(())
    }

    /// Replaces the held rows with their projections.
    fn project_held(&mut self) -> Result<(), QueryError> {
        if self.schema.is_none() {
            self.schema = Some(super::prepare_projection_schema(&self.context)?);
        }
        let mut held = std::mem::take(&mut self.held).into_iter();
        while held.len() > 0 {
            let rows = held.by_ref().take(HELD_ROWS).collect::<Vec<_>>();
            let replaced = rows.iter().try_fold(0_usize, |bytes, row| {
                Ok::<_, QueryError>(bytes.saturating_add(row.unleased_body_bytes()?))
            })?;
            // The projection charges the rows it replaces, so they must not
            // be charged here as well.
            self.held_memory
                .shrink_to(self.held_memory.bytes().saturating_sub(replaced));
            let projected = self.project(rows)?;
            self.projected.extend(projected);
        }
        Ok(())
    }

    fn project(&self, mut rows: Vec<BatchRow>) -> Result<Vec<Batch>, QueryError> {
        let context = &self.context;
        let schema = self
            .schema
            .as_ref()
            .and_then(|schema| schema.schema.as_ref());
        let has_arrays = schema.is_some_and(|schema| {
            schema
                .fields
                .iter()
                .any(|field| matches!(field.data_type, DataType::Array(_)))
        });
        if has_arrays {
            let capacity = rows.capacity();
            super::prepare_inputs(&mut rows, capacity, schema, context.controls)?;
        }
        let batches = vec![rows];
        let mut memory = ProjectionOutputMemory::admit(
            context.controls,
            context.session,
            &batches,
            context.returning,
        )?;
        let mut projected = memory.project(context.controls, batches, |batches, charge| {
            projection::project_batches_charging(
                batches,
                context.returning,
                &filter::evaluation::ProjectionValueContext {
                    params: context.params,
                    search: None,
                    functions: context.user_functions,
                    session: context.session,
                    resolver: None,
                },
                charge,
            )
        })?;
        batch::settle(
            context.controls,
            &mut projected,
            Some(memory.into_reservation()),
        )?;
        Ok(projected)
    }

    /// The statement's result: `affected` rows written and the rows returned.
    pub(in super::super) fn finish(mut self, affected: usize) -> Result<QueryResult, QueryError> {
        if !self.is_wanted() {
            return command_output::counted(
                self.context.command_prefix,
                affected,
                self.context.controls,
            );
        }
        #[cfg(test)]
        super::super::dml_returning_tests::observe(
            super::super::dml_returning_tests::Phase::Entry,
            self.context.controls,
            affected,
            &self.held,
            self.held.capacity(),
        );
        if exists_projection::contains_routine_subquery(
            self.context.returning,
            self.context.user_functions,
        ) {
            let rows = std::mem::take(&mut self.held);
            // The projection charges the rows it is given.
            self.held_memory.shrink_to(0);
            return super::build(&self.context, affected, rows);
        }
        self.project_held()?;
        #[cfg(test)]
        if let [projected] = self.projected.as_slice() {
            super::super::dml_returning_tests::observe(
                super::super::dml_returning_tests::Phase::Projected,
                self.context.controls,
                affected,
                projected,
                projected.capacity(),
            );
        }
        let columns = dml_returning_columns(
            self.context.returning,
            self.schema
                .as_ref()
                .and_then(|schema| schema.schema.as_ref()),
            self.context.user_functions,
        );
        super::finish(&self.context, affected, &columns, self.projected)
    }
}

/// Whether an item calls a stored routine, which can read what the statement
/// has written so far.
fn calls_routine(returning: &[SelectItem], routines: &HashMap<String, FunctionMeta>) -> bool {
    if routines.is_empty() {
        return false;
    }
    let is_routine = |name: &str| {
        routines.contains_key(name) || routines.contains_key(&name.to_ascii_lowercase())
    };
    let mut calls = |expression: &Expr| matches!(expression, Expr::Function(function) if is_routine(&function.name));
    returning.iter().any(|item| match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
        SelectItem::Expr { expr, .. } => expr.any_descendant_or_self(&mut calls),
        SelectItem::Function { function, .. } => {
            is_routine(&function.name)
                || function
                    .args
                    .iter()
                    .any(|argument| argument.any_descendant_or_self(&mut calls))
        }
        SelectItem::WindowFunction { .. } => true,
    })
}
