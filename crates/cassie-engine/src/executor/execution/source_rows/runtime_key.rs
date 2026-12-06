//! Transient expression identities for aggregate state and computed group fields.

use std::fmt::{Debug, Write as _};

use crate::sql::ast::{ArraySubscript, Expr, FunctionCall};

pub(super) fn aggregate(function: &FunctionCall) -> String {
    let mut key = RuntimeKey::new();
    key.function(function);
    key.0
}

pub(super) fn expression(expr: &Expr) -> String {
    let mut key = RuntimeKey::new();
    key.expr(expr);
    key.0
}

struct RuntimeKey(String);

impl RuntimeKey {
    fn new() -> Self {
        Self("\0cassie_expression:".to_string())
    }

    fn text(&mut self, value: &str) {
        let _ = write!(self.0, "{}:{value}", value.len());
    }

    fn metadata(&mut self, value: &impl Debug) {
        self.text(&format!("{value:?}"));
    }

    fn count(&mut self, value: usize) {
        let _ = write!(self.0, "{value}:");
    }

    fn flag(&mut self, value: bool) {
        self.0.push(if value { '1' } else { '0' });
    }

    fn list(&mut self, values: &[Expr]) {
        self.count(values.len());
        for value in values {
            self.expr(value);
        }
    }

    fn optional(&mut self, value: Option<&Expr>) {
        self.flag(value.is_some());
        if let Some(value) = value {
            self.expr(value);
        }
    }

    fn function(&mut self, function: &FunctionCall) {
        self.0.push_str("function:");
        self.text(&function.name.to_ascii_lowercase());
        self.flag(function.is_distinct());
        self.list(&function.args);
        self.optional(function.filter.as_deref());
        self.count(function.order_by.len());
        for order in &function.order_by {
            self.metadata(&(&order.direction, order.nulls));
            self.expr(&order.expr);
        }
    }

    fn text_node(&mut self, tag: &str, value: &str) {
        self.0.push_str(tag);
        self.text(value);
    }

    fn node(&mut self, tag: &str, metadata: &impl Debug, children: &[&Expr]) {
        self.0.push_str(tag);
        self.metadata(metadata);
        for child in children {
            self.expr(child);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Column(name) => self.text_node("column:", name),
            Expr::StringLiteral(value) => self.text_node("string:", value),
            Expr::NumericLiteral(value) => self.text_node("numeric:", value),
            Expr::Param(index) => self.node("param:", index, &[]),
            Expr::NumberLiteral(value) => self.node("float:", &value.to_bits(), &[]),
            Expr::IntegerLiteral(value) => self.node("int:", value, &[]),
            Expr::BoolLiteral(value) => self.node("bool:", value, &[]),
            Expr::Null => self.0.push_str("null:"),
            Expr::Function(function) => self.function(function),
            Expr::Binary { left, op, right } => self.node("binary:", op, &[left, right]),
            Expr::TruthTest {
                expr,
                truth,
                negated,
            } => {
                self.node("truth:", &(truth, negated), &[expr]);
            }
            Expr::IsNull { expr, negated } => self.node("is_null:", negated, &[expr]),
            Expr::InList {
                expr,
                values,
                negated,
            } => {
                self.node("in:", negated, &[expr]);
                self.list(values);
            }
            Expr::Like {
                expr,
                pattern,
                escape,
                case_insensitive,
            } => {
                self.node("like:", case_insensitive, &[expr, pattern, escape]);
            }
            Expr::Between {
                expr,
                low,
                high,
                negated,
                symmetric,
            } => {
                self.node("between:", &(negated, symmetric), &[expr, low, high]);
            }
            Expr::Not { expr } => {
                self.0.push_str("not:");
                self.expr(expr);
            }
            Expr::RowCompare(comparison) => {
                self.node("row:", &comparison.op, &[]);
                self.list(&comparison.left);
                self.list(&comparison.right);
            }
            Expr::UnaryNumeric { expr, op } => self.node("unary:", op, &[expr]),
            Expr::IntegerNegate { expr, width } => self.node("negate:", width, &[expr]),
            Expr::Cast {
                expr,
                data_type,
                source_type,
                identity,
            } => {
                self.node("cast:", &(data_type, source_type, identity), &[expr]);
            }
            Expr::Collate { expr, collation } => {
                self.text_node("collate:", collation);
                self.expr(expr);
            }
            Expr::ArraySubscript { array, subscripts } => self.array(array, subscripts),
            Expr::Case {
                operand,
                branches,
                else_expr,
            } => {
                self.case(operand.as_deref(), branches, else_expr.as_deref());
            }
            Expr::Exists(statement) => self.node("exists:", statement, &[]),
            Expr::Subquery(subquery) => {
                self.node(
                    "subquery:",
                    &(&subquery.kind, &subquery.query, &subquery.data_type),
                    &[],
                );
            }
        }
    }

    fn array(&mut self, array: &Expr, subscripts: &[ArraySubscript]) {
        self.0.push_str("subscript:");
        self.expr(array);
        self.count(subscripts.len());
        for subscript in subscripts {
            match subscript {
                ArraySubscript::Index(index) => {
                    self.0.push_str("index:");
                    self.expr(index);
                }
                ArraySubscript::Slice { lower, upper } => {
                    self.0.push_str("slice:");
                    self.optional(lower.as_ref());
                    self.optional(upper.as_ref());
                }
            }
        }
    }

    fn case(
        &mut self,
        operand: Option<&Expr>,
        branches: &[(Expr, Expr)],
        else_expr: Option<&Expr>,
    ) {
        self.0.push_str("case:");
        self.optional(operand);
        self.count(branches.len());
        for (when, then) in branches {
            self.expr(when);
            self.expr(then);
        }
        self.optional(else_expr);
    }
}
