use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;

use super::bound::{self, Bound};
use super::capability::{self, Capability};
use super::scalar::Environment;
use super::{
    check_controls, check_lane_controls, invalid, owner_bytes, Cell, Column, QueryError, TypedBatch,
};
use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::filter::SearchContext;
use crate::sql::ast::{BinaryOp, Expr, SelectItem};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};

fn projection_width(projection: &[SelectItem], schema_width: usize) -> usize {
    projection
        .iter()
        .map(|item| {
            if matches!(item, SelectItem::Wildcard) {
                schema_width
            } else {
                1
            }
        })
        .sum()
}

/// A statement owns the expression and its resolved schema. Only the physical
/// column views and their dictionary shortcuts are bound per input batch.
pub(crate) struct Program<'a> {
    expr: &'a Expr,
    schema: Arc<cassie_runtime::accounted::Accounted<super::Schema>>,
    native: bool,
    prepared: Prepared,
    _memory: QueryMemoryReservation,
}

impl<'a> Program<'a> {
    pub(crate) fn compile(
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
        expr: &'a Expr,
        params: &[Value],
    ) -> Result<Self, QueryError> {
        let native =
            capability::expression(expr, batch.schema(), params) == Capability::NativeTyped;
        let (prepared, memory) = prepared_date_literals(controls, expr, batch, native)?;
        Ok(Self {
            expr,
            schema: Arc::clone(&batch.schema),
            native,
            prepared,
            _memory: memory,
        })
    }

    pub(crate) fn project(
        &self,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
    ) -> Result<TypedBatch, QueryError> {
        let env = Environment {
            controls,
            params,
            functions,
            session,
            search: None,
        };
        let mut scratch = controls.reserve_query_memory(add(
            size_of::<Column>(),
            size_of::<(String, crate::types::DataType)>(),
        )?)?;
        let (column, label, ty) = self.column(batch, None, &env, &mut scratch)?;
        TypedBatch::from_views(
            controls,
            &[(label.into(), ty)],
            &[column],
            batch.len(),
            None,
        )
    }

    fn column(
        &self,
        batch: &TypedBatch,
        alias: Option<&str>,
        env: &Environment<'_>,
        scratch: &mut QueryMemoryReservation,
    ) -> Result<(Column, String, crate::types::DataType), QueryError> {
        let controls = env.controls;
        let expr = self.expr;
        if !Arc::ptr_eq(&self.schema, &batch.schema)
            && self.schema.get().as_slice() != batch.schema()
        {
            return Err(invalid("compiled projection schema changed"));
        }
        let type_owner = env.result_type(batch, expr)?;
        scratch.try_grow(add(
            alias.map_or_else(|| expr.implicit_output_name().len(), str::len),
            data_type_clone_bytes(type_owner.get())?,
        )?)?;
        let mut memory = controls.reserve_query_memory(mul(batch.len(), size_of::<Value>())?)?;
        let mut values = Vec::with_capacity(batch.len());
        let bound_memory = if self.native && batch.len() > 0 {
            Some(bound::admit(controls, expr)?)
        } else {
            None
        };
        let bound = bound_memory
            .as_ref()
            .map(|_| Bound::bind(expr, batch, env.params, &self.prepared));
        for lane in 0..batch.len() {
            check_lane_controls(controls, lane)?;
            if let Some(bound) = &bound {
                let value = bound.eval(batch, lane)?;
                memory.try_grow(super::scalar::cell_heap(value)?)?;
                values.push(value.to_owned());
            } else {
                let value = env.evaluate(batch, lane, expr)?;
                memory.try_grow(value_clone_bytes(value.get())?)?;
                values.push(value.get().clone());
            }
        }
        drop(bound);
        drop(bound_memory);
        let column = Column::from_values(controls, type_owner.get(), &values)?;
        let label = alias.map_or_else(|| expr.implicit_output_name(), str::to_owned);
        Ok((column, label, type_owner.get().clone()))
    }
}

impl TypedBatch {
    pub(crate) fn filter(
        &self,
        controls: &QueryExecutionControls,
        expression: &Expr,
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
    ) -> Result<Self, QueryError> {
        self.filter_searching(controls, expression, params, functions, session, None)
    }

    /// [`Self::filter`] for an expression that searches with the settings of
    /// `search`.
    pub(crate) fn filter_searching(
        &self,
        controls: &QueryExecutionControls,
        expression: &Expr,
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
        search: Option<&SearchContext>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let native =
            capability::expression(expression, self.schema(), params) == Capability::NativeTyped;
        let (date_literals, literal_memory) =
            prepared_date_literals(controls, expression, self, native)?;
        let env = Environment {
            controls,
            params,
            functions,
            session,
            search,
        };
        let bytes = owner_bytes::<Vec<usize>>(mul(self.len(), size_of::<usize>())?)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut positions = Vec::with_capacity(self.len());
        if let Some(ranges) = super::integer_filter::compile(self, expression, params) {
            super::integer_filter::select(
                &ranges,
                self.selected_positions(),
                self.len(),
                controls,
                &mut positions,
            )?;
            drop(ranges);
            drop(date_literals);
            drop(literal_memory);
            return Ok(Self {
                schema: Arc::clone(&self.schema),
                columns: Arc::clone(&self.columns),
                domain: self.domain,
                selection: Some(Arc::new(super::admitted(positions, memory))),
            });
        }
        let bound_memory = if native && self.len() > 0 {
            Some(bound::admit(controls, expression)?)
        } else {
            None
        };
        let bound = bound_memory
            .as_ref()
            .map(|_| Bound::bind(expression, self, params, &date_literals));
        for lane in 0..self.len() {
            check_lane_controls(controls, lane)?;
            let selected = if let Some(bound) = &bound {
                truth(bound.eval(self, lane)?)?
            } else {
                let value = env.evaluate(self, lane, expression)?;
                truth(Cell::Scalar(value.get()))?
            };
            if selected == Some(true) {
                positions.push(self.position(lane)?);
            }
        }
        let selection = super::admitted(positions, memory);
        drop(bound);
        drop(bound_memory);
        drop(date_literals);
        drop(literal_memory);
        Ok(Self {
            schema: Arc::clone(&self.schema),
            columns: Arc::clone(&self.columns),
            domain: self.domain,
            selection: Some(Arc::new(selection)),
        })
    }

    pub(crate) fn project(
        &self,
        controls: &QueryExecutionControls,
        projection: &[SelectItem],
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
    ) -> Result<Self, QueryError> {
        self.project_searching(controls, projection, params, functions, session, None)
    }

    /// [`Self::project`] for expressions that search with the settings of
    /// `search`.
    pub(crate) fn project_searching(
        &self,
        controls: &QueryExecutionControls,
        projection: &[SelectItem],
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
        search: Option<&SearchContext>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let env = Environment {
            controls,
            params,
            functions,
            session,
            search,
        };
        let count = projection_width(projection, self.schema().len());
        let mut scratch = controls.reserve_query_memory(mul(
            count,
            add(
                size_of::<Column>(),
                size_of::<(String, crate::types::DataType)>(),
            )?,
        )?)?;
        let mut schema = Vec::with_capacity(count);
        let mut columns = Vec::with_capacity(count);
        for item in projection {
            match item {
                SelectItem::Wildcard => {
                    let declares_id = self
                        .schema()
                        .iter()
                        .any(|(name, _)| crate::types::row_identity::is_legacy_id_column(name));
                    for (index, (name, data_type)) in self.schema().iter().enumerate() {
                        if declares_id && crate::types::row_identity::is_row_identity_column(name) {
                            continue;
                        }
                        scratch.try_grow(add(
                            mul(name.len(), 32)?,
                            data_type_clone_bytes(data_type)?,
                        )?)?;
                        let label = crate::sql::ColumnIdentifierPath::parse(name)
                            .map_or_else(|_| name.clone(), |column| column.display_name().into());
                        schema.push((label, data_type.clone()));
                        columns.push(self.project_column(controls, index)?);
                    }
                }
                SelectItem::Column { name, alias } => {
                    scratch.try_grow(add(
                        mul(name.len(), 32)?,
                        alias.as_ref().map_or(name.len(), String::len),
                    )?)?;
                    let index = self
                        .column_index(name)
                        .ok_or_else(|| invalid("projection column is absent"))?;
                    let key = alias.clone().unwrap_or_else(|| {
                        crate::sql::ColumnIdentifierPath::parse(name)
                            .map_or_else(|_| name.clone(), |column| column.implicit_output_label())
                    });
                    scratch.try_grow(data_type_clone_bytes(&self.schema()[index].1)?)?;
                    schema.push((key.into(), self.schema()[index].1.clone()));
                    columns.push(self.project_column(controls, index)?);
                }
                SelectItem::Expr { expr, alias } => {
                    let (column, label, data_type) = self.project_expression(
                        controls,
                        expr,
                        alias.as_deref(),
                        &env,
                        &mut scratch,
                    )?;
                    columns.push(column);
                    schema.push((label.into(), data_type));
                }
                _ => {
                    return Err(invalid(
                        "projection uses an existing scalar operator boundary",
                    ));
                }
            }
        }
        Self::from_views(controls, &schema, &columns, self.len(), None)
    }

    fn project_expression(
        &self,
        controls: &QueryExecutionControls,
        expr: &Expr,
        alias: Option<&str>,
        env: &Environment<'_>,
        scratch: &mut QueryMemoryReservation,
    ) -> Result<(Column, String, crate::types::DataType), QueryError> {
        let type_owner = env.result_type(self, expr)?;
        scratch.try_grow(add(
            alias.map_or_else(|| expr.implicit_output_name().len(), str::len),
            data_type_clone_bytes(type_owner.get())?,
        )?)?;
        let mut memory = controls.reserve_query_memory(mul(self.len(), size_of::<Value>())?)?;
        let mut values = Vec::with_capacity(self.len());
        let native =
            capability::expression(expr, self.schema(), env.params) == Capability::NativeTyped;
        let (date_literals, literal_memory) = prepared_date_literals(controls, expr, self, native)?;
        let bound_memory = if native && self.len() > 0 {
            Some(bound::admit(controls, expr)?)
        } else {
            None
        };
        let bound = bound_memory
            .as_ref()
            .map(|_| Bound::bind(expr, self, env.params, &date_literals));
        for lane in 0..self.len() {
            check_lane_controls(controls, lane)?;
            if let Some(bound) = &bound {
                let value = bound.eval(self, lane)?;
                memory.try_grow(super::scalar::cell_heap(value)?)?;
                values.push(value.to_owned());
            } else {
                let value = env.evaluate(self, lane, expr)?;
                memory.try_grow(value_clone_bytes(value.get())?)?;
                values.push(value.get().clone());
            }
        }
        drop(bound);
        drop(bound_memory);
        drop(date_literals);
        drop(literal_memory);
        let column = Column::from_values(controls, type_owner.get(), &values)?;
        let label = alias.map_or_else(|| expr.implicit_output_name(), str::to_owned);
        Ok((column, label, type_owner.get().clone()))
    }

    /// Hands each lane's value of a natively evaluable `expr` to `visit` without building a
    /// column. Returns `Ok(false)`, visiting nothing, when `expr` is not native.
    pub(crate) fn visit_native(
        &self,
        controls: &QueryExecutionControls,
        expr: &Expr,
        params: &[Value],
        mut visit: impl FnMut(usize, Cell<'_>) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        if capability::expression(expr, self.schema(), params) != Capability::NativeTyped {
            return Ok(false);
        }
        let (date_literals, literal_memory) = prepared_date_literals(controls, expr, self, true)?;
        if self.len() > 0 {
            let bound_memory = bound::admit(controls, expr)?;
            let bound = Bound::bind(expr, self, params, &date_literals);
            for lane in 0..self.len() {
                visit(lane, bound.eval(self, lane)?)?;
            }
            drop(bound);
            drop(bound_memory);
        }
        drop(date_literals);
        drop(literal_memory);
        Ok(true)
    }

    /// [`Self::visit_native`] for a consumer that only needs the integers: an
    /// expression whose shape has a chunked form is answered a chunk of lanes
    /// at a time and `visit` gets each chunk, in lane order. Any lane
    /// the chunks cannot answer (the shape has no chunked form, or a chunk
    /// would raise an error) goes to `visit` as a lane with the lane
    /// evaluator's answer, NULLs included, so the lane evaluator raises that
    /// lane's error. `false` means the expression is not native and nothing
    /// was visited.
    ///
    /// # Errors
    /// Interruption, memory limits, or the first error a visitor returns.
    pub(crate) fn visit_integer_chunks(
        &self,
        controls: &QueryExecutionControls,
        expr: &Expr,
        params: &[Value],
        mut visit: impl FnMut(ChunkVisit<'_>) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        if capability::expression(expr, self.schema(), params) != Capability::NativeTyped {
            return Ok(false);
        }
        if self.len() == 0 {
            return Ok(true);
        }
        let (date_literals, _literal_memory) = prepared_date_literals(controls, expr, self, true)?;
        let _bound_memory = bound::admit(controls, expr)?;
        let bound = Bound::bind(expr, self, params, &date_literals);
        let mut start = 0;
        if bound.is_chunked() {
            let _vector_memory = bound::admit_vectors(controls, expr)?;
            while start < self.len() {
                super::check_lane_controls(controls, start)?;
                let answered = bound::Chunk::new(self, start)
                    .and_then(|chunk| bound.vector(&chunk).map(|vector| (chunk, vector)))
                    .and_then(|(chunk, vector)| vector.integers(chunk.len()));
                let Some((values, valid)) = answered else {
                    break;
                };
                visit(ChunkVisit::Chunk {
                    values: &values,
                    valid: &valid,
                })?;
                start += bound::CHUNK;
            }
        }
        for lane in start..self.len() {
            visit(ChunkVisit::Lane(lane, bound.eval(self, lane)?))?;
        }
        Ok(true)
    }

    fn project_column(
        &self,
        controls: &QueryExecutionControls,
        index: usize,
    ) -> Result<Column, QueryError> {
        let column = &self.columns.get()[index];
        self.selection.as_ref().map_or_else(
            || Ok(column.clone()),
            |positions| column.gather(controls, positions.get()),
        )
    }
}

/// One lane of `expr` as the bound evaluator answers it.
#[cfg(test)]
pub(super) fn native_value<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    expr: &'a Expr,
    params: &'a [Value],
) -> Result<Cell<'a>, QueryError> {
    super::bound::Bound::bind(expr, batch, params, &UNPREPARED).eval(batch, lane)
}

/// One lane of `expr` as the per-lane interpreter answers it.
#[cfg(test)]
pub(super) fn interpreted_value<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    expr: &'a Expr,
    params: &'a [Value],
) -> Result<Cell<'a>, QueryError> {
    native_value_with_date_literals(batch, lane, expr, params, &UNPREPARED)
}

pub(super) fn native_value_with_date_literals<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    expr: &'a Expr,
    params: &'a [Value],
    date_literals: &'a Prepared,
) -> Result<Cell<'a>, QueryError> {
    match expr {
        Expr::Column(name) => match date_literals.column(expr) {
            Some(index) => batch.cell(index, lane),
            None => native_column(batch, name, lane),
        },
        Expr::Param(index) => Ok(params.get(*index).map_or(Cell::Null, Cell::Scalar)),
        Expr::IntegerLiteral(value) => Ok(Cell::Integer(*value)),
        Expr::NumberLiteral(value) => Ok(Cell::Float(*value)),
        Expr::BoolLiteral(value) => Ok(Cell::Boolean(*value)),
        Expr::StringLiteral(value) => {
            Ok(prepared_date_literal(expr, date_literals).unwrap_or(Cell::Text(value)))
        }
        Expr::Cast { .. } => prepared_date_literal(expr, date_literals)
            .ok_or_else(|| invalid("native DATE literal was not prepared")),
        Expr::Null => Ok(Cell::Null),
        Expr::TruthTest {
            expr,
            truth: target,
            negated,
        } => Ok(Cell::Boolean(target.evaluate(
            truth(native_value_with_date_literals(
                batch,
                lane,
                expr,
                params,
                date_literals,
            )?)?,
            *negated,
        ))),
        Expr::IsNull { expr, negated } => Ok(Cell::Boolean(
            is_null(native_value_with_date_literals(
                batch,
                lane,
                expr,
                params,
                date_literals,
            )?) != *negated,
        )),
        Expr::Not { expr } => Ok(truth(native_value_with_date_literals(
            batch,
            lane,
            expr,
            params,
            date_literals,
        )?)?
        .map_or(Cell::Null, |value| Cell::Boolean(!value))),
        Expr::IntegerNegate { expr, width } => super::native_scalar::integer_negate(
            *width,
            native_value_with_date_literals(batch, lane, expr, params, date_literals)?,
        ),
        Expr::Binary {
            left,
            op: op @ (BinaryOp::And | BinaryOp::Or),
            right,
        } => native_logical(batch, lane, (left, op, right), params, date_literals),
        Expr::Binary { left, op, right } => {
            let left = native_value_with_date_literals(batch, lane, left, params, date_literals)?;
            let right = native_value_with_date_literals(batch, lane, right, params, date_literals)?;
            native_operator(op, left, right)
        }
        Expr::Case {
            operand: None,
            branches,
            else_expr,
        } => {
            for (condition, value) in branches {
                let condition =
                    native_value_with_date_literals(batch, lane, condition, params, date_literals)?;
                if truth(condition)? == Some(true) {
                    return native_value_with_date_literals(
                        batch,
                        lane,
                        value,
                        params,
                        date_literals,
                    );
                }
            }
            else_expr.as_deref().map_or(Ok(Cell::Null), |value| {
                native_value_with_date_literals(batch, lane, value, params, date_literals)
            })
        }
        Expr::InList {
            expr,
            values,
            negated,
        } => {
            let probe = native_value_with_date_literals(batch, lane, expr, params, date_literals)?;
            super::native_scalar::in_list(probe, values, *negated)
        }
        _ => Err(invalid("unqualified native expression kernel")),
    }
}

/// One non-logical binary operator over two evaluated operands.
/// What [`TypedBatch::visit_integer_chunks`] hands its visitor.
#[derive(Clone, Copy)]
pub(crate) enum ChunkVisit<'a> {
    /// The values a chunk answered, with `valid` false for a NULL.
    Chunk {
        values: &'a [i64],
        valid: &'a [bool],
    },
    /// The lane evaluator's answer for one lane.
    Lane(usize, Cell<'a>),
}

pub(super) fn native_operator<'a>(
    op: &BinaryOp,
    left: Cell<'a>,
    right: Cell<'a>,
) -> Result<Cell<'a>, QueryError> {
    match op {
        BinaryOp::Integer { operation, width } => {
            super::native_scalar::integer_arithmetic(*operation, *width, left, right)
        }
        BinaryOp::Eq | BinaryOp::NotEq
            if super::native_scalar::is_text_cell(left)
                || super::native_scalar::is_text_cell(right) =>
        {
            super::native_scalar::text_equality(matches!(op, BinaryOp::NotEq), left, right)
        }
        _ => native_binary(op, left, right),
    }
}

fn native_column<'a>(
    batch: &'a TypedBatch,
    name: &str,
    lane: usize,
) -> Result<Cell<'a>, QueryError> {
    let index = batch
        .column_index(name)
        .ok_or_else(|| invalid("native column is absent"))?;
    batch.cell(index, lane)
}

/// As the scalar evaluator does, a deciding left operand skips the right one.
fn native_logical<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    (left, op, right): (&'a Expr, &BinaryOp, &'a Expr),
    params: &'a [Value],
    date_literals: &'a Prepared,
) -> Result<Cell<'a>, QueryError> {
    let left = native_value_with_date_literals(batch, lane, left, params, date_literals)?;
    if truth(left)? == Some(matches!(op, BinaryOp::Or)) {
        return Ok(left);
    }
    let right = native_value_with_date_literals(batch, lane, right, params, date_literals)?;
    native_binary(op, left, right)
}

pub(super) fn native_binary<'a>(
    op: &BinaryOp,
    left: Cell<'a>,
    right: Cell<'a>,
) -> Result<Cell<'a>, QueryError> {
    if matches!(op, BinaryOp::And | BinaryOp::Or) {
        let (left, right) = (truth(left)?, truth(right)?);
        let value = match (op, left, right) {
            (BinaryOp::And, Some(false), _)
            | (BinaryOp::And, _, Some(false))
            | (BinaryOp::Or, Some(false), Some(false)) => Some(false),
            (BinaryOp::And, Some(true), Some(true))
            | (BinaryOp::Or, Some(true), _)
            | (BinaryOp::Or, _, Some(true)) => Some(true),
            _ => None,
        };
        return Ok(value.map_or(Cell::Null, Cell::Boolean));
    }
    if matches!(op, BinaryOp::IsDistinctFrom | BinaryOp::IsNotDistinctFrom) {
        // Two NULLs are not distinct and one NULL is distinct; otherwise
        // the same admitted primitive/date order as native `=` decides.
        let equal = match (is_null(left), is_null(right)) {
            (true, true) => true,
            (true, false) | (false, true) => false,
            (false, false) => comparison_order(left, right)?.is_eq(),
        };
        return Ok(Cell::Boolean(
            equal == matches!(op, BinaryOp::IsNotDistinctFrom),
        ));
    }
    if is_null(left) || is_null(right) {
        return Ok(Cell::Null);
    }
    let order = comparison_order(left, right)?;
    Ok(Cell::Boolean(match op {
        BinaryOp::Eq => order.is_eq(),
        BinaryOp::NotEq => !order.is_eq(),
        BinaryOp::Lt => order.is_lt(),
        BinaryOp::Lte => !order.is_gt(),
        BinaryOp::Gt => order.is_gt(),
        BinaryOp::Gte => !order.is_lt(),
        _ => return Err(invalid("unqualified native binary kernel")),
    }))
}

/// What one native expression resolves once per batch, keyed by expression node
/// address: typed DATE literals and the batch column each column reference reads.
#[derive(Default)]
pub(super) struct Prepared {
    literals: Vec<(usize, Value)>,
    columns: Vec<(usize, usize)>,
}

#[cfg(test)]
pub(super) static UNPREPARED: Prepared = Prepared {
    literals: Vec::new(),
    columns: Vec::new(),
};

impl Prepared {
    pub(super) fn column(&self, expr: &Expr) -> Option<usize> {
        let identity = std::ptr::from_ref(expr) as usize;
        self.columns
            .binary_search_by_key(&identity, |(key, _)| *key)
            .ok()
            .map(|index| self.columns[index].1)
    }
}

pub(super) fn prepared_date_literal<'a>(
    expr: &Expr,
    date_literals: &'a Prepared,
) -> Option<Cell<'a>> {
    let identity = std::ptr::from_ref(expr) as usize;
    let literals = &date_literals.literals;
    literals
        .binary_search_by_key(&identity, |(key, _)| *key)
        .ok()
        .map(|index| Cell::Scalar(&literals[index].1))
}

fn column_reference_count(expr: &Expr) -> usize {
    let mut count = usize::from(matches!(expr, Expr::Column(_)));
    expr.for_each_child(|child| count = count.saturating_add(column_reference_count(child)));
    count
}

fn collect_columns(expr: &Expr, batch: &TypedBatch, output: &mut Vec<(usize, usize)>) {
    if let Expr::Column(name) = expr {
        if let Some(index) = batch.column_index(name) {
            output.push((std::ptr::from_ref(expr) as usize, index));
        }
    }
    expr.for_each_child(|child| collect_columns(child, batch, output));
}

fn date_literal_count(
    expr: &Expr,
    schema: &[(crate::types::ColumnName, crate::types::DataType)],
) -> usize {
    let own = matches!(expr, Expr::Binary { left, right, .. }
        if capability::date_literal_pair(left, right, schema).is_some());
    let mut count = usize::from(own);
    expr.for_each_child(|child| count = count.saturating_add(date_literal_count(child, schema)));
    count
}

pub(super) fn prepared_bytes(count: usize, references: usize) -> Result<usize, QueryError> {
    Ok(add(
        mul(count, size_of::<(usize, Value)>())?,
        mul(references, size_of::<(usize, usize)>())?,
    )?)
}

pub(super) fn prepared_date_literals(
    controls: &QueryExecutionControls,
    expr: &Expr,
    batch: &TypedBatch,
    native: bool,
) -> Result<(Prepared, QueryMemoryReservation), QueryError> {
    if !native {
        return Ok((Prepared::default(), controls.reserve_query_memory(0)?));
    }
    let schema = batch.schema();
    let count = date_literal_count(expr, schema);
    let references = column_reference_count(expr);
    let memory = controls.reserve_query_memory(prepared_bytes(count, references)?)?;
    let mut literals = Vec::with_capacity(count);
    if count > 0 {
        collect_date_literals(expr, schema, &mut literals)?;
        literals.sort_unstable_by_key(|(identity, _)| *identity);
    }
    debug_assert_eq!(literals.len(), count);
    let mut columns = Vec::with_capacity(references);
    collect_columns(expr, batch, &mut columns);
    columns.sort_unstable_by_key(|(identity, _)| *identity);
    Ok((Prepared { literals, columns }, memory))
}

fn collect_date_literals(
    expr: &Expr,
    schema: &[(crate::types::ColumnName, crate::types::DataType)],
    output: &mut Vec<(usize, Value)>,
) -> Result<(), QueryError> {
    if let Expr::Binary { left, right, .. } = expr {
        if let Some((literal, text)) = capability::date_literal_pair(left, right, schema) {
            let days = crate::types::extended::temporal::parse_date(
                text,
                crate::types::extended::temporal::default_session(),
            )
            .map_err(cassie_runtime::CassieError::from)
            .map_err(QueryError::from)?;
            output.push((
                std::ptr::from_ref(literal) as usize,
                Value::Typed(crate::types::typed::TypedValue::Date(days)),
            ));
        }
    }
    let mut result = Ok(());
    expr.for_each_child(|child| {
        if result.is_ok() {
            result = collect_date_literals(child, schema, output);
        }
    });
    result
}

fn numeric_order(left: Cell<'_>, right: Cell<'_>) -> Result<std::cmp::Ordering, QueryError> {
    crate::executor::semantic::compare_numeric_values(&numeric(left)?, &numeric(right)?)
        .ok_or_else(|| invalid("native comparison requires numeric values"))
}

fn comparison_order(left: Cell<'_>, right: Cell<'_>) -> Result<std::cmp::Ordering, QueryError> {
    match (date_day(left), date_day(right)) {
        (Some(left), Some(right)) => Ok(left.cmp(&right)),
        _ => numeric_order(left, right),
    }
}

fn date_day(value: Cell<'_>) -> Option<i32> {
    match value {
        Cell::Scalar(Value::Typed(crate::types::typed::TypedValue::Date(days))) => Some(*days),
        _ => None,
    }
}

pub(super) fn is_null(value: Cell<'_>) -> bool {
    matches!(value, Cell::Null | Cell::Scalar(Value::Null))
}

pub(super) fn truth(value: Cell<'_>) -> Result<Option<bool>, QueryError> {
    match value {
        Cell::Null | Cell::Scalar(Value::Null) => Ok(None),
        Cell::Boolean(value) => Ok(Some(value)),
        Cell::Scalar(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(QueryError::General(
            "Boolean expression requires BOOLEAN or SQL NULL".to_owned(),
        )),
    }
}

fn numeric(value: Cell<'_>) -> Result<Value, QueryError> {
    match value {
        Cell::Integer(value) => Ok(Value::Int64(value)),
        Cell::Float(value) => Ok(Value::Float64(value)),
        Cell::Scalar(Value::Int64(value)) => Ok(Value::Int64(*value)),
        Cell::Scalar(Value::Float64(value)) => Ok(Value::Float64(*value)),
        _ => Err(invalid("native comparison value is not numeric")),
    }
}
