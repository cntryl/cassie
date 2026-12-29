//! Conservative ownership bound for one plan-local descriptor.
use super::super::Output;
use super::{Binding, Executable, Star};
use crate::sql::ast::{BinaryOp, Expr};
use crate::sql::parse_analysis::expression_clone_bytes;
use crate::types::{ColumnName, DataType};
use cassie_runtime::controls::QueryExecutionControls;
use std::mem::size_of;

const LIMIT: usize = 64 * 1024;

fn primitive(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Text
            | DataType::Boolean
            | DataType::Date
            | DataType::Null
    )
}

struct Bytes(usize);

impl Bytes {
    fn add(&mut self, bytes: usize) -> Option<()> {
        self.0 = self.0.checked_add(bytes)?;
        (self.0 <= LIMIT).then_some(())
    }

    fn vector<T>(&mut self, values: &Vec<T>) -> Option<()> {
        self.add(values.capacity().checked_mul(size_of::<T>())?)
    }

    fn expression(&mut self, controls: &QueryExecutionControls, expr: &Expr) -> Option<()> {
        self.add(expression_clone_bytes(expr, 0, controls).ok()?)?;
        self.owners(expr)
    }

    /// Clone-footprint includes expression nodes and text lengths. Bound
    /// the full collection capacities too, including spare slots.
    fn owners(&mut self, expr: &Expr) -> Option<()> {
        match expr {
            Expr::Column(text) | Expr::StringLiteral(text) => self.add(text.capacity())?,
            Expr::Param(_)
            | Expr::IntegerLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::Null
            | Expr::Not { .. }
            | Expr::IsNull { .. }
            | Expr::TruthTest { .. }
            | Expr::IntegerNegate { .. }
            | Expr::Between { .. }
            | Expr::Binary {
                op:
                    BinaryOp::Integer { .. }
                    | BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Modulo
                    | BinaryOp::Eq
                    | BinaryOp::NotEq
                    | BinaryOp::Lt
                    | BinaryOp::Lte
                    | BinaryOp::Gt
                    | BinaryOp::Gte
                    | BinaryOp::And
                    | BinaryOp::Or
                    | BinaryOp::IsDistinctFrom
                    | BinaryOp::IsNotDistinctFrom,
                ..
            } => {}
            Expr::Cast {
                data_type,
                source_type,
                ..
            } if primitive(data_type) && source_type.as_ref().is_none_or(primitive) => {}
            Expr::Case { branches, .. } => self.vector(branches)?,
            Expr::InList { values, .. } => self.vector(values)?,
            Expr::Function(function)
                if function.name.eq_ignore_ascii_case("coalesce")
                    && function.filter.is_none()
                    && function.order_by.is_empty() =>
            {
                self.add(function.name.capacity())?;
                self.vector(&function.args)?;
                self.vector(&function.order_by)?;
            }
            _ => return None,
        }
        expr.try_visit_children(|child| self.owners(child).ok_or(()))
            .ok()
    }

    fn binding(&mut self, binding: &Binding) -> Option<()> {
        self.add(binding.database.capacity())?;
        self.vector(&binding.path)?;
        for entry in &binding.path {
            self.add(entry.capacity())?;
        }
        if let Some(database) = &binding.default_database {
            self.add(database.capacity())?;
        }
        self.vector(&binding.oids)
    }

    fn join(&mut self, controls: &QueryExecutionControls, star: &Star) -> Option<()> {
        self.vector(&star.join.relations)?;
        self.vector(&star.join.edges)?;
        self.vector(&star.join.joined_filter)?;
        for relation in &star.join.relations {
            self.add(relation.collection.capacity())?;
            self.add(relation.qualifier.capacity())?;
            self.add(relation.schema.collection.capacity())?;
            self.vector(&relation.schema.fields)?;
            for field in &relation.schema.fields {
                if field.domain.is_some() || !primitive(&field.data_type) {
                    return None;
                }
                self.add(field.name.capacity())?;
            }
            self.vector(&relation.fields)?;
            for field in &relation.fields {
                self.add(field.capacity())?;
            }
            self.vector(&relation.filter)?;
            for expr in &relation.filter {
                self.expression(controls, expr)?;
            }
        }
        for edge in &star.join.edges {
            self.add(edge.dimension_key.capacity())?;
            self.add(edge.probe_key.capacity())?;
        }
        Some(())
    }

    fn projection(&mut self, controls: &QueryExecutionControls, star: &Star) -> Option<()> {
        self.vector(&star.specs)?;
        self.vector(&star.program.hidden)?;
        self.vector(&star.program.outputs)?;
        for spec in &star.specs {
            self.add(spec.function.capacity())?;
            self.add(ColumnName::text_bytes(spec.name.len()))?;
            for expr in spec.filter.iter().chain(&spec.expression) {
                self.expression(controls, expr)?;
            }
        }
        for output in &star.program.outputs {
            if let Output::Expression { expr, name }
            | Output::Zero {
                default: expr,
                name,
                ..
            } = output
            {
                self.add(ColumnName::text_bytes(name.len()))?;
                self.expression(controls, expr)?;
            }
        }
        Some(())
    }
}

pub(super) fn measure(
    controls: &QueryExecutionControls,
    star: &Star,
    binding: &Binding,
) -> Option<usize> {
    let mut bytes = Bytes(size_of::<Executable>() + 2 * size_of::<usize>());
    bytes.binding(binding)?;
    bytes.join(controls, star)?;
    bytes.projection(controls, star)?;
    Some(bytes.0)
}
