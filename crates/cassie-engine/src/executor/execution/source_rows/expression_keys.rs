//! Grouped output identities and the legacy names used by stored rollups.

use std::fmt::Write as _;

use crate::sql::ast::{Expr, FunctionCall};

pub(crate) fn group_expr_name(expr: &Expr) -> String {
    match expr {
        Expr::Column(name) => name.clone(),
        _ => expr_key(expr),
    }
}

pub(crate) fn aggregate_signature(function: &FunctionCall) -> String {
    ExpressionKey::Runtime.aggregate(function)
}

pub(crate) fn expr_key(expr: &Expr) -> String {
    ExpressionKey::Runtime.expression(expr)
}

pub(in crate::executor::execution) fn legacy_rollup_expression_key(expr: &Expr) -> String {
    ExpressionKey::LegacyRollup.expression(expr)
}

pub(in crate::executor::execution) fn legacy_rollup_aggregate_alias(
    function: &FunctionCall,
) -> String {
    ExpressionKey::LegacyRollup.aggregate(function)
}

#[derive(Clone, Copy)]
enum ExpressionKey {
    Runtime,
    LegacyRollup,
}

impl ExpressionKey {
    fn aggregate(self, function: &FunctionCall) -> String {
        let expr_key = |expr: &Expr| self.expression(expr);
        let mut signature = format!(
            "{}({})",
            function.name.to_ascii_lowercase(),
            function
                .args
                .iter()
                .map(expr_key)
                .collect::<Vec<_>>()
                .join(",")
        );
        if function.is_distinct() {
            signature.push_str(" DISTINCT");
        }
        for order in &function.order_by {
            let _ = write!(
                &mut signature,
                " ORDER({}:{:?}:{:?})",
                expr_key(&order.expr),
                order.direction,
                order.nulls
            );
        }
        if let Some(filter) = &function.filter {
            let _ = write!(&mut signature, " FILTER({})", expr_key(filter));
        }
        signature
    }

    fn expression(self, expr: &Expr) -> String {
        let expr_key = |expr: &Expr| self.expression(expr);
        match expr {
            Expr::Case {
                operand,
                branches,
                else_expr,
            } => self.case_key(operand.as_deref(), branches, else_expr.as_deref()),
            Expr::Column(name) => name.clone(),
            Expr::Param(index) => format!("${}", index + 1),
            Expr::Null => "null".to_string(),
            Expr::BoolLiteral(value) => value.to_string(),
            Expr::NumberLiteral(value) => value.to_string(),
            Expr::IntegerLiteral(value) => value.to_string(),
            Expr::NumericLiteral(value) => format!("numeric:{value}"),
            Expr::StringLiteral(value) => format!("'{value}'"),
            Expr::Function(function) => self.aggregate(function),
            Expr::Binary { left, op, right } => {
                let left = expr_key(left);
                let right = expr_key(right);
                match self {
                    Self::Runtime => format!(
                        "\0cassie_binary:{op:?}:{}:{left}:{}:{right}",
                        left.len(),
                        right.len()
                    ),
                    Self::LegacyRollup => format!("{left}{op:?}{right}"),
                }
            }
            Expr::TruthTest {
                expr,
                truth,
                negated,
            } => format!("{} {}", expr_key(expr), truth.label(*negated)),
            Expr::IsNull { expr, negated } => {
                format!(
                    "{} is{} null",
                    expr_key(expr),
                    if *negated { " not" } else { "" }
                )
            }
            Expr::InList {
                expr,
                values,
                negated,
            } => format!(
                "{}{} in ({})",
                expr_key(expr),
                if *negated { " not" } else { "" },
                values.iter().map(expr_key).collect::<Vec<_>>().join(",")
            ),
            Expr::Like {
                expr,
                pattern,
                escape,
                case_insensitive,
            } => format!(
                "({} {} {} ESCAPE {})",
                expr_key(expr),
                if *case_insensitive { "ILIKE" } else { "LIKE" },
                expr_key(pattern),
                expr_key(escape)
            ),
            Expr::Between {
                expr,
                low,
                high,
                negated,
                symmetric,
            } => format!(
                "{}{} between{} {} and {}",
                expr_key(expr),
                if *negated { " not" } else { "" },
                if *symmetric { " symmetric" } else { "" },
                expr_key(low),
                expr_key(high)
            ),
            Expr::Not { expr } => format!("not {}", expr_key(expr)),
            Expr::RowCompare(comparison) => format!(
                "row:{:?}:{:?}:{:?}",
                comparison.op,
                comparison.left.iter().map(expr_key).collect::<Vec<_>>(),
                comparison.right.iter().map(expr_key).collect::<Vec<_>>()
            ),
            Expr::UnaryNumeric { expr, op } => format!("unary:{op:?}({})", expr_key(expr)),
            Expr::IntegerNegate { expr, width } => format!("negate:{width:?}({})", expr_key(expr)),
            Expr::Cast {
                expr,
                data_type,
                source_type,
                identity,
            } => format!(
                "{}::{data_type:?}[{source_type:?},{identity:?}]",
                expr_key(expr)
            ),
            Expr::Collate { expr, collation } => format!("{} collate {collation}", expr_key(expr)),
            Expr::ArraySubscript { array, subscripts } => {
                self.array_subscript_key(array, subscripts)
            }
            Expr::Exists(_) => "exists".to_string(),
            Expr::Subquery(subquery) => self.subquery_key(subquery),
        }
    }

    fn array_subscript_key(
        self,
        array: &Expr,
        subscripts: &[crate::sql::ast::ArraySubscript],
    ) -> String {
        let expr_key = |expr: &Expr| self.expression(expr);
        let mut key = expr_key(array);
        for subscript in subscripts {
            match subscript {
                crate::sql::ast::ArraySubscript::Index(index) => {
                    let _ = write!(key, "[{}]", expr_key(index));
                }
                crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                    let _ = write!(
                        key,
                        "[{}:{}]",
                        lower.as_ref().map_or(String::new(), expr_key),
                        upper.as_ref().map_or(String::new(), expr_key)
                    );
                }
            }
        }
        key
    }

    fn case_key(
        self,
        operand: Option<&Expr>,
        branches: &[(Expr, Expr)],
        else_expr: Option<&Expr>,
    ) -> String {
        let expr_key = |expr: &Expr| self.expression(expr);
        let mut key = format!("case {}", operand.map_or(String::new(), expr_key));
        for (when, then) in branches {
            let _ = write!(key, " when {} then {}", expr_key(when), expr_key(then));
        }
        if let Some(else_expr) = else_expr {
            let _ = write!(key, " else {}", expr_key(else_expr));
        }
        key.push_str(" end");
        key
    }

    fn subquery_key(self, subquery: &crate::sql::ast::SubqueryExpr) -> String {
        let expr_key = |expr: &Expr| self.expression(expr);
        format!(
            "subquery:{:?}:{}:{:?}",
            subquery.kind,
            subquery.query.raw_sql,
            subquery.operands().iter().map(expr_key).collect::<Vec<_>>()
        )
    }
}
