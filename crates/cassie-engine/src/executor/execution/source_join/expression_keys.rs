//! The pairs of rows that an equality of two expressions can join. Each side
//! is computed once per row, and the whole condition is still evaluated for
//! every pair that is left.

use super::super::super::exists_correlated::contains_exists;
use super::super::super::subquery_eval::is_interruption;
use super::super::super::subquery_runs::{of_known_kinds, semantic_key, ByHash, Kind};
use super::super::super::volatile_plan_inspection::expression_evaluates_volatile;
use super::keys::column_belongs_to;
use super::{check_timeout_at, filter, scoped, BatchRow, Expr, JoinKind, JoinRowsSpec, QueryError};
use super::{SourceExecutionEnv, Value};
use crate::executor::semantic::SemanticKey;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::BinaryOp;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, value_clone_bytes};

pub(super) struct Candidates {
    left: Vec<Option<SemanticKey>>,
    right: ByHash<Vec<usize>>,
    _memory: QueryMemoryReservation,
}

impl Candidates {
    /// `None` when the condition has no such equality, or when its values do
    /// not tell which rows are equal. An error in a value can belong to a pair
    /// that another condition rules out, so every pair is then compared.
    pub(super) fn of(
        env: &SourceExecutionEnv<'_>,
        spec: &JoinRowsSpec<'_>,
        (left_columns, right_columns): (&[String], &[String]),
    ) -> Result<Option<Self>, QueryError> {
        if matches!(spec.kind, JoinKind::Cross)
            || spec
                .predicate_context
                .is_some_and(|context| context.calls_readers)
        {
            return Ok(None);
        }
        let mut terms = Vec::new();
        conjuncts(spec.on, &mut terms);
        let (left_keys, right_keys): (Vec<_>, Vec<_>) = terms
            .into_iter()
            .filter_map(|term| sides(env, term, left_columns, right_columns))
            .unzip();
        if left_keys.is_empty() {
            return Ok(None);
        }
        let mut kinds = vec![None; left_keys.len()];
        let mut memory = env.controls.reserve_query_memory(0)?;
        let mut keys_of = |keys: &[&Expr], rows: &[BatchRow]| {
            row_keys(env, spec, (keys, rows), &mut kinds, &mut memory)
        };
        let Some(right_keys) = keys_of(&right_keys, spec.right_rows)? else {
            return Ok(None);
        };
        let Some(left) = keys_of(&left_keys, spec.left_rows)? else {
            return Ok(None);
        };
        let mut right = ByHash::<Vec<usize>>::new();
        for (position, key) in right_keys.into_iter().enumerate() {
            if let Some(key) = key {
                right.get_or_insert(key, Vec::new).push(position);
            }
        }
        Ok(Some(Self {
            left,
            right,
            _memory: memory,
        }))
    }

    /// The right rows that the left row at `position` can join, in order.
    pub(super) fn of_left(&self, position: usize) -> &[usize] {
        self.left[position]
            .as_ref()
            .and_then(|key| self.right.get(key))
            .map_or(&[], Vec::as_slice)
    }
}

/// The sides of an equality, the one that reads the left rows first.
fn sides<'e>(
    env: &SourceExecutionEnv<'_>,
    term: &'e Expr,
    left_columns: &[String],
    right_columns: &[String],
) -> Option<(&'e Expr, &'e Expr)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    let reads_only = |expr: &Expr, own: &[String], other: &[String]| {
        let mut reads = false;
        let mentions_other = expr.any_descendant_or_self(&mut |node| {
            let Expr::Column(name) = node else {
                return false;
            };
            reads = true;
            !column_belongs_to(name, own, other)
        });
        reads && !mentions_other
    };
    let (first, second) = if reads_only(left, left_columns, right_columns)
        && reads_only(right, right_columns, left_columns)
    {
        (left, right)
    } else if reads_only(right, left_columns, right_columns)
        && reads_only(left, right_columns, left_columns)
    {
        (right, left)
    } else {
        return None;
    };
    let is_stable =
        !contains_exists(term) && !expression_evaluates_volatile(term, &env.cassie.catalog);
    is_stable.then_some((first, second))
}

/// The key of every row, which is `None` when it equals nothing. `None`
/// instead of the keys when a value is an error or of another kind.
fn row_keys(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinRowsSpec<'_>,
    (keys, rows): (&[&Expr], &[BatchRow]),
    kinds: &mut [Option<Kind>],
    memory: &mut QueryMemoryReservation,
) -> Result<Option<Vec<Option<SemanticKey>>>, QueryError> {
    let context = spec.predicate_context;
    let outer = context.and_then(|context| context.outer_scope);
    let mut found = Vec::with_capacity(rows.len());
    for (lane, row) in rows.iter().enumerate() {
        check_timeout_at(env.controls, lane)?;
        let scoped_row;
        let row = if outer.is_some() {
            scoped_row = scoped(row.clone(), outer);
            &scoped_row
        } else {
            row
        };
        let mut values: Vec<Value> = Vec::with_capacity(keys.len());
        for key in keys {
            let value = filter::evaluate_expr_value(
                row,
                key,
                env.params,
                context.and_then(|context| context.search),
                env.user_functions,
                env.session,
                None,
            );
            match value {
                Ok(value) => values.push(value),
                Err(error) if is_interruption(&error) => return Err(error),
                Err(_) => return Ok(None),
            }
        }
        if !of_known_kinds(&values, kinds) {
            return Ok(None);
        }
        let mut bytes = hash_table_bytes::<(Option<SemanticKey>, usize)>(1)?;
        for value in &values {
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
        memory.try_grow(bytes)?;
        found.push(semantic_key(&values));
    }
    Ok(Some(found))
}
