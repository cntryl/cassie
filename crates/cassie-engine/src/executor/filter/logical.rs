//! A contiguous AND/OR tree has one ordered constant walk. Keep only the
//! predicate decisions and subtree scratch counts, never rows or bound values.
use super::super::{
    binary_scalar, constants, eval_scalar_with_context, BinaryOp, EvalContext, Expr,
    PredicateResult, QueryError, RowAccess, ScalarValue,
};
use super::execution_controls;
use cassie_runtime::controls::QueryMemoryReservation;
use std::sync::OnceLock;

#[derive(Default)]
struct Node {
    right: usize,
    functions: usize,
    decision: Option<PredicateResult>,
}

pub(in crate::executor::filter) struct Plan {
    nodes: Vec<Node>,
    _memory: Option<QueryMemoryReservation>,
}

type Branch<'a> = (&'a Expr, &'a BinaryOp, &'a Expr);

fn branch(expr: &Expr) -> Option<Branch<'_>> {
    match expr {
        Expr::Binary {
            left,
            op: op @ (BinaryOp::And | BinaryOp::Or),
            right,
        } => Some((left, op, right)),
        _ => None,
    }
}

// A direct column or parameter has a per-row predicate type check. Even
// immutable calls and casts may depend on execution controls or session state.
fn reusable_term(expr: &Expr) -> bool {
    let simple = |expr: &Expr| {
        matches!(
            expr,
            Expr::Column(_)
                | Expr::Param(_)
                | Expr::IntegerLiteral(_)
                | Expr::BoolLiteral(_)
                | Expr::Null
        )
    };
    match expr {
        Expr::Binary {
            left,
            op:
                BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Gt
                | BinaryOp::Gte
                | BinaryOp::Lt
                | BinaryOp::Lte,
            right,
        } => simple(left) && simple(right),
        Expr::Between {
            expr, low, high, ..
        } => matches!(**expr, Expr::Column(_)) && simple(low) && simple(high),
        Expr::InList { expr, values, .. } => simple(expr) && values.iter().all(simple),
        Expr::BoolLiteral(_) | Expr::Null => true,
        _ => false,
    }
}

fn count((left, _, right): Branch<'_>) -> usize {
    1 + branch(left).map_or(0, count) + branch(right).map_or(0, count)
}

// Preorder offsets allow both passes to skip an entire decided subtree.
fn layout(
    (left, _, right): Branch<'_>,
    nodes: &mut Vec<Node>,
    context: EvalContext<'_>,
    reusable: &mut bool,
) -> usize {
    let start = nodes.len();
    nodes.push(Node::default());
    let mut functions = 0;
    for (side, operand) in [left, right].into_iter().enumerate() {
        if side == 1 {
            nodes[start].right = nodes.len() - start;
        }
        functions += if let Some(child) = branch(operand) {
            layout(child, nodes, context, reusable)
        } else {
            *reusable &= reusable_term(operand);
            context
                .session
                .map_or(0, |session| session.statement_function_count(operand))
        };
    }
    nodes[start].functions = functions;
    functions
}

fn resolve<R: RowAccess + ?Sized>(
    row: &R,
    expression: Branch<'_>,
    context: EvalContext<'_>,
    nodes: &mut [Node],
) -> Result<Option<ScalarValue>, QueryError> {
    let (left, op, right) = expression;
    let offset = nodes[0].right;
    let value = constants::logical_with(
        left,
        op,
        right,
        row,
        context,
        execution_controls(context),
        |operand| {
            let Some(child) = branch(operand) else {
                return constants::value(operand, row, context);
            };
            #[cfg(test)]
            constants::record_constant_visit();
            if let Some(session) = context.session {
                session.check_statement_interruption()?;
            }
            let start = if std::ptr::eq(operand, left) {
                1
            } else {
                offset
            };
            resolve(row, child, context, &mut nodes[start..])
        },
    )?;
    nodes[0].decision = value
        .as_ref()
        .map(ScalarValue::predicate_result)
        .transpose()?;
    Ok(value)
}

fn operand<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    context: EvalContext<'_>,
    nodes: &[Node],
) -> Result<ScalarValue, QueryError> {
    let Some(child) = branch(expr) else {
        return eval_scalar_with_context(row, expr, context);
    };
    super::super::evaluation::admit_leaf(row, expr, context)?;
    let _scratch = context
        .session
        .map(|session| session.reserve_statement_text_scratch(nodes[0].functions))
        .transpose()?;
    run(row, child, context, nodes)
}

fn run<R: RowAccess + ?Sized>(
    row: &R,
    (left, op, right): Branch<'_>,
    context: EvalContext<'_>,
    nodes: &[Node],
) -> Result<ScalarValue, QueryError> {
    let node = &nodes[0];
    if let Some(decision) = node.decision {
        return Ok(decision.into_scalar());
    }
    let left = operand(row, left, context, &nodes[1..])?;
    if matches!(&left, ScalarValue::Bool(value) if *value == matches!(op, BinaryOp::Or)) {
        return Ok(left);
    }
    let right = operand(row, right, context, &nodes[node.right..])?;
    binary_scalar(&left, op, &right, execution_controls(context))
}

pub(super) fn evaluate<R: RowAccess + ?Sized>(
    row: &R,
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    context: EvalContext<'_>,
    cache: Option<&OnceLock<Plan>>,
) -> Result<ScalarValue, QueryError> {
    let expression = (left, op, right);
    if let Some(plan) = cache.and_then(OnceLock::get) {
        let _scratch = if let Some(session) = context.session {
            session.check_statement_interruption()?;
            session.reserve_statement_text_scratch(plan.nodes[0].functions)?
        } else {
            None
        };
        return run(row, expression, context, &plan.nodes);
    }
    let size = count(expression);
    let bytes = cassie_runtime::memory::retained::mul(size, std::mem::size_of::<Node>())?;
    let memory = execution_controls(context)
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()?;
    let mut nodes = Vec::new();
    nodes
        .try_reserve_exact(size)
        .map_err(|error| cassie_runtime::memory::owned::allocation_error(&error))?;
    if nodes.capacity() != size {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "logical filter allocation exceeds admission".into(),
        )
        .into());
    }
    let mut reusable = cache.is_some();
    let functions = layout(expression, &mut nodes, context, &mut reusable);
    // A filter owns its root reservation here. Scalar callers already hold
    // theirs in eval_scalar_with_context before dispatching the binary node.
    let _scratch = if cache.is_some() {
        context
            .session
            .map(|session| session.reserve_statement_text_scratch(functions))
            .transpose()?
    } else {
        None
    };
    resolve(row, expression, context, &mut nodes)?;
    let plan = Plan {
        nodes,
        _memory: memory,
    };
    if let Some(cache) = cache.filter(|_| reusable) {
        let _ = cache.set(plan);
        return run(
            row,
            expression,
            context,
            &cache.get().expect("published filter").nodes,
        );
    }
    run(row, expression, context, &plan.nodes)
}

pub(in crate::executor::filter) fn filter<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    context: EvalContext<'_>,
    cache: &OnceLock<Plan>,
) -> Result<ScalarValue, QueryError> {
    let Some((left, op, right)) = branch(expr) else {
        return eval_scalar_with_context(row, expr, context);
    };
    super::super::evaluation::admit_leaf(row, expr, context)?;
    evaluate(row, left, op, right, context, Some(cache))
}
