use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;

use super::capability::{self, Capability};
use super::scalar::Environment;
use super::{check_controls, invalid, owner_bytes, Cell, Column, QueryError, TypedBatch};
use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::retained_memory::{add, data_type_clone_bytes, mul, value_clone_bytes};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::{BinaryOp, Expr, SelectItem};
use crate::types::Value;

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

impl TypedBatch {
    pub(crate) fn filter(
        &self,
        controls: &QueryExecutionControls,
        expression: &Expr,
        params: &[Value],
        functions: &HashMap<String, FunctionMeta>,
        session: Option<&CassieSession>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let native =
            capability::expression(expression, self.schema(), params) == Capability::NativeTyped;
        let (date_literals, literal_memory) =
            prepared_date_literals(controls, expression, self.schema(), native)?;
        let env = Environment {
            controls,
            params,
            functions,
            session,
        };
        let bytes = owner_bytes::<Vec<usize>>(mul(self.len(), size_of::<usize>())?)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut positions = Vec::with_capacity(self.len());
        for lane in 0..self.len() {
            check_controls(controls)?;
            let selected = if native {
                truth(native_value_with_date_literals(
                    self,
                    lane,
                    expression,
                    params,
                    &date_literals,
                )?)?
            } else {
                let value = env.evaluate(self, lane, expression)?;
                truth(Cell::Scalar(value.get()))?
            };
            if selected == Some(true) {
                positions.push(self.position(lane)?);
            }
        }
        let selection = super::admitted(positions, memory);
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
        check_controls(controls)?;
        let env = Environment {
            controls,
            params,
            functions,
            session,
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
                            .map_or_else(|_| name.clone(), |column| column.display_name());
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
                    schema.push((key, self.schema()[index].1.clone()));
                    columns.push(self.project_column(controls, index)?);
                }
                SelectItem::Expr { expr, alias } => {
                    let type_owner = env.result_type(self, expr)?;
                    scratch.try_grow(add(
                        alias
                            .as_ref()
                            .map_or_else(|| expr.implicit_output_name().len(), String::len),
                        data_type_clone_bytes(type_owner.get())?,
                    )?)?;
                    let mut memory =
                        controls.reserve_query_memory(mul(self.len(), size_of::<Value>())?)?;
                    let mut values = Vec::with_capacity(self.len());
                    let native = capability::expression(expr, self.schema(), params)
                        == Capability::NativeTyped;
                    let (date_literals, literal_memory) =
                        prepared_date_literals(controls, expr, self.schema(), native)?;
                    for lane in 0..self.len() {
                        check_controls(controls)?;
                        if native {
                            let value = native_value_with_date_literals(
                                self,
                                lane,
                                expr,
                                params,
                                &date_literals,
                            )?;
                            memory.try_grow(super::scalar::cell_heap(value)?)?;
                            values.push(value.to_owned());
                        } else {
                            let value = env.evaluate(self, lane, expr)?;
                            memory.try_grow(value_clone_bytes(value.get())?)?;
                            values.push(value.get().clone());
                        }
                    }
                    drop(date_literals);
                    drop(literal_memory);
                    columns.push(Column::from_values(controls, type_owner.get(), &values)?);
                    schema.push((
                        alias.clone().unwrap_or_else(|| expr.implicit_output_name()),
                        type_owner.get().clone(),
                    ));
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

pub(super) fn native_value<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    expr: &'a Expr,
    params: &'a [Value],
) -> Result<Cell<'a>, QueryError> {
    native_value_with_date_literals(batch, lane, expr, params, &[])
}

fn native_value_with_date_literals<'a>(
    batch: &'a TypedBatch,
    lane: usize,
    expr: &'a Expr,
    params: &'a [Value],
    date_literals: &'a [(usize, Value)],
) -> Result<Cell<'a>, QueryError> {
    match expr {
        Expr::Column(name) => batch.cell(
            batch
                .column_index(name)
                .ok_or_else(|| invalid("native column is absent"))?,
            lane,
        ),
        Expr::Param(index) => Ok(params.get(*index).map_or(Cell::Null, Cell::Scalar)),
        Expr::IntegerLiteral(value) => Ok(Cell::Integer(*value)),
        Expr::NumberLiteral(value) => Ok(Cell::Float(*value)),
        Expr::BoolLiteral(value) => Ok(Cell::Boolean(*value)),
        Expr::StringLiteral(value) => {
            let identity = expr as *const Expr as usize;
            Ok(date_literals
                .binary_search_by_key(&identity, |(key, _)| *key)
                .ok()
                .map_or(Cell::Text(value), |index| {
                    Cell::Scalar(&date_literals[index].1)
                }))
        }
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
        Expr::Binary { left, op, right } => {
            let left = native_value_with_date_literals(batch, lane, left, params, date_literals)?;
            let right = native_value_with_date_literals(batch, lane, right, params, date_literals)?;
            if matches!(op, BinaryOp::And | BinaryOp::Or) {
                let (left, right) = (truth(left)?, truth(right)?);
                let value = match (op, left, right) {
                    (BinaryOp::And, Some(false), _) | (BinaryOp::And, _, Some(false)) => {
                        Some(false)
                    }
                    (BinaryOp::And, Some(true), Some(true))
                    | (BinaryOp::Or, Some(true), _)
                    | (BinaryOp::Or, _, Some(true)) => Some(true),
                    (BinaryOp::Or, Some(false), Some(false)) => Some(false),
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
        _ => Err(invalid("unqualified native expression kernel")),
    }
}

fn date_literal_count(expr: &Expr, schema: &[(String, crate::types::DataType)]) -> usize {
    let own = matches!(expr, Expr::Binary { left, right, .. }
        if capability::date_literal_pair(left, right, schema).is_some());
    let mut count = usize::from(own);
    expr.for_each_child(|child| count = count.saturating_add(date_literal_count(child, schema)));
    count
}

fn prepared_date_literals(
    controls: &QueryExecutionControls,
    expr: &Expr,
    schema: &[(String, crate::types::DataType)],
    native: bool,
) -> Result<(Vec<(usize, Value)>, QueryMemoryReservation), QueryError> {
    let count = native
        .then(|| date_literal_count(expr, schema))
        .unwrap_or(0);
    let memory = controls.reserve_query_memory(mul(count, size_of::<(usize, Value)>())?)?;
    let mut literals = Vec::with_capacity(count);
    if native {
        collect_date_literals(expr, schema, &mut literals)?;
        literals.sort_unstable_by_key(|(identity, _)| *identity);
    }
    debug_assert_eq!(literals.len(), count);
    Ok((literals, memory))
}

fn collect_date_literals(
    expr: &Expr,
    schema: &[(String, crate::types::DataType)],
    output: &mut Vec<(usize, Value)>,
) -> Result<(), QueryError> {
    if let Expr::Binary { left, right, .. } = expr {
        if let Some((literal, text)) = capability::date_literal_pair(left, right, schema) {
            let days = crate::types::extended::temporal::parse_date(
                text,
                crate::types::extended::temporal::default_session(),
            )
            .map_err(crate::app::CassieError::from)
            .map_err(QueryError::from)?;
            output.push((
                literal as *const Expr as usize,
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

fn is_null(value: Cell<'_>) -> bool {
    matches!(value, Cell::Null | Cell::Scalar(Value::Null))
}

fn truth(value: Cell<'_>) -> Result<Option<bool>, QueryError> {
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
