//! Explicit one-lane scalar-expression boundary. Native kernels never construct this row.
use std::collections::HashMap;
use std::mem::size_of;

use super::{check_controls, Cell, QueryError, TypedBatch};
use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::batch::RowAccess;
use crate::executor::expression_work::{expression_work, extracted_part, own_operand, Operand};
use crate::executor::filter;
use crate::sql::ast::Expr;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul, serialized_json_bytes, value_clone_bytes};
use cassie_runtime::CassieError;

struct ScalarRow<'a> {
    entries: Vec<(ColumnName, Value)>,
    schema: &'a [(ColumnName, DataType)],
}

impl RowAccess for ScalarRow<'_> {
    fn get(&self, name: &str) -> Option<&Value> {
        <[(ColumnName, Value)] as RowAccess>::get(&self.entries, name)
    }
    fn entries(&self) -> &[(ColumnName, Value)] {
        &self.entries
    }
    fn column_type(&self, name: &str) -> Option<&DataType> {
        column_index(self.schema, name).map(|index| &self.schema[index].1)
    }
    fn entry_type(&self, index: usize) -> Option<&DataType> {
        self.schema.get(index).map(|(_, data_type)| data_type)
    }
    fn has_array_types(&self) -> bool {
        self.schema
            .iter()
            .any(|(_, data_type)| matches!(data_type, DataType::Array(_)))
    }
}

fn column_index(schema: &[(ColumnName, DataType)], name: &str) -> Option<usize> {
    schema
        .iter()
        .position(|(column, _)| column == name)
        .or_else(|| {
            let reference = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
            let candidates = reference.row_lookup_candidates();
            schema
                .iter()
                .position(|(column, _)| candidates.iter().any(|candidate| candidate == column))
        })
}

fn cell_operand(batch: &TypedBatch, index: usize, lane: usize) -> Result<Operand, CassieError> {
    match batch.cell(index, lane).map_err(CassieError::from)? {
        Cell::Text(text) => Ok(Operand::plain(text.len())),
        Cell::Scalar(value) => Operand::of(value),
        _ => Ok(Operand::default()),
    }
}

/// Bytes that a copy of the cell holds outside its slot.
fn cell_copy(batch: &TypedBatch, index: usize, lane: usize) -> Result<usize, CassieError> {
    match batch.cell(index, lane).map_err(CassieError::from)? {
        Cell::Text(text) => Ok(text.len()),
        Cell::Scalar(value) => value_clone_bytes(value),
        _ => Ok(0),
    }
}

pub(super) struct Environment<'a> {
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) params: &'a [Value],
    pub(super) functions: &'a HashMap<String, FunctionMeta>,
    pub(super) session: Option<&'a CassieSession>,
    /// The settings of the columns that the expression searches.
    pub(super) search: Option<&'a filter::SearchContext>,
}

impl Environment<'_> {
    pub(super) fn evaluate(
        &self,
        batch: &TypedBatch,
        lane: usize,
        expr: &Expr,
    ) -> Result<Accounted<Value>, QueryError> {
        check_controls(self.controls)?;
        let row_bytes = (0..batch.schema().len()).try_fold(
            mul(batch.schema().len(), size_of::<(ColumnName, Value)>())?,
            |bytes, index| add(bytes, cell_copy(batch, index, lane)?),
        )?;
        // The lane's own copy, then what evaluating the expression over it can hold.
        let leaf = |expr: &Expr| match expr {
            Expr::Column(name) => match column_index(batch.schema(), name) {
                Some(index) => cell_operand(batch, index, lane),
                // A reference to a whole row copies each of its values.
                None => Ok(Operand::plain(row_bytes)),
            },
            _ => own_operand(expr, self.params),
        };
        let document = |name: &str| {
            let index = column_index(batch.schema(), name)?;
            match batch.cell(index, lane) {
                Ok(Cell::Scalar(Value::Json(document))) => Some(document),
                _ => None,
            }
        };
        // The evaluation below takes its controls from the session.
        let controls = self
            .session
            .and_then(CassieSession::statement_execution_controls);
        let work = expression_work(expr, &leaf, &|expr| {
            extracted_part(expr, self.params, &document, controls)
        })?;
        let evaluation = add(add(work.operands, work.result)?, 1024)?;
        let memory = self
            .controls
            .reserve_query_memory(add(row_bytes, evaluation)?)?;
        let mut entries = Vec::with_capacity(batch.schema().len());
        for (index, (name, _)) in batch.schema().iter().enumerate() {
            entries.push((name.clone(), batch.cell(index, lane)?.to_owned()));
        }
        let row = ScalarRow {
            entries,
            schema: batch.schema(),
        };
        let value = filter::evaluate_expr_value(
            &row,
            expr,
            self.params,
            self.search,
            self.functions,
            self.session,
            None,
        )?;
        check_controls(self.controls)?;
        Ok(super::admitted(value, memory))
    }

    pub(super) fn result_type(
        &self,
        batch: &TypedBatch,
        expr: &Expr,
    ) -> Result<Accounted<DataType>, QueryError> {
        let bytes = batch.schema().iter().try_fold(
            add(
                1024,
                add(
                    mul(self.params.len(), size_of::<i32>())?,
                    mul(batch.schema().len(), size_of::<crate::types::FieldSchema>())?,
                )?,
            )?,
            |bytes, (name, data_type)| {
                add(
                    bytes,
                    add(
                        mul(name.len(), 64)?,
                        cassie_runtime::memory::retained::data_type_clone_bytes(data_type)?,
                    )?,
                )
            },
        )?;
        let memory = self.controls.reserve_query_memory(mul(
            add(bytes, literal_bytes(expr, self.params)?)?,
            expression_weight(expr),
        )?)?;
        let schema = batch
            .schema()
            .iter()
            .map(|(name, data_type)| (name.to_string(), data_type.clone()))
            .collect::<crate::types::Schema>();
        let parameter_types = self.params.iter().map(parameter_oid).collect::<Vec<_>>();
        let data_type =
            crate::sql::binder::infer_expr_type(expr, &schema, self.functions, &parameter_types)
                .unwrap_or(DataType::Null);
        Ok(super::admitted(data_type, memory))
    }
}

fn parameter_oid(value: &Value) -> i32 {
    let data_type = match value {
        Value::Null => DataType::Null,
        Value::Bool(_) => DataType::Boolean,
        Value::Int64(_) => DataType::BigInt,
        Value::Float64(_) => DataType::Float,
        Value::String(_) => DataType::Text,
        Value::Vector(value) => DataType::Vector(Some(value.values.len())),
        Value::Json(_) => DataType::Json,
        Value::Array(_) => return 0,
        Value::Typed(value) => value.extended_data_type(),
    };
    i32::try_from(data_type.type_oid()).unwrap_or(0)
}

pub(crate) fn cell_heap(cell: Cell<'_>) -> Result<usize, cassie_runtime::CassieError> {
    match cell {
        Cell::Text(text) => Ok(text.len()),
        Cell::Scalar(Value::Json(value)) => add(
            cassie_runtime::accounted::json::retained_bytes(value)?
                - size_of::<serde_json::Value>(),
            serialized_json_bytes(value)?,
        ),
        Cell::Scalar(value) => value_clone_bytes(value),
        _ => Ok(0),
    }
}

fn expression_weight(expr: &Expr) -> usize {
    let mut weight = 4_usize;
    expr.for_each_child(|child| {
        weight = weight.saturating_add(expression_weight(child));
    });
    weight
}

fn literal_bytes(expr: &Expr, params: &[Value]) -> Result<usize, CassieError> {
    let mut bytes = own_operand(expr, params)?.value;
    expr.try_visit_children(|child| {
        bytes = add(bytes, literal_bytes(child, params)?)?;
        Ok::<_, CassieError>(())
    })?;
    Ok(bytes)
}
