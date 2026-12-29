//! Identify small lists of repeated inputs once. Only their answers, keyed
//! by the batch's original positions, live across aggregate consumers.
use super::{
    check_controls, consume_spec, fold_integer_visit, predicate, QueryError,
    QueryExecutionControls, Spec, State, TypedBatch,
};
use crate::executor::typed_batch::IntegerMemo;
use crate::sql::ast::{BinaryOp, Expr};
use cassie_runtime::controls::QueryMemoryReservation;
use std::borrow::Borrow;

const MAX_SPECS: usize = 16;

#[derive(Clone, Copy)]
enum Entry {
    Barrier,
    Single,
    Shared { slot: usize, branch: bool },
}

pub(super) struct Inputs {
    entries: [Entry; MAX_SPECS],
    floor: Option<usize>,
}

struct Key<'a> {
    expr: &'a Expr,
    branch: bool,
}

fn pair(expr: &Expr) -> bool {
    matches!(expr, Expr::Binary { op: BinaryOp::Integer { .. }, left, right }
        if matches!(left.as_ref(), Expr::Column(_)) && matches!(right.as_ref(), Expr::Column(_)))
}

fn key<E: Borrow<Expr>>(spec: &Spec<E>) -> Option<Key<'_>> {
    if spec.distinct.is_some()
        || !matches!(
            spec.state,
            State::Sum { .. } | State::Count(_) | State::Avg { .. }
        )
    {
        return None;
    }
    let expr = spec.expression.as_ref()?.borrow();
    if pair(expr) {
        return Some(Key {
            expr,
            branch: false,
        });
    }
    let Expr::Case {
        operand: None,
        branches,
        else_expr,
    } = expr
    else {
        return None;
    };
    let [(_, value)] = branches.as_slice() else {
        return None;
    };
    if !matches!(
        else_expr.as_deref(),
        None | Some(Expr::IntegerLiteral(_) | Expr::Null)
    ) {
        return None;
    }
    if pair(value) {
        Some(Key {
            expr: value,
            branch: true,
        })
    } else if matches!(
        value,
        Expr::Column(_) | Expr::IntegerLiteral(_) | Expr::Null
    ) {
        Some(Key {
            expr,
            branch: false,
        })
    } else {
        None
    }
}

/// Compare only supported nodes. No serialized keys, expression clones or
/// algebraic equivalences: operator width and operand order both matter.
fn same(left: &Expr, right: &Expr) -> bool {
    match (left, right) {
        (Expr::Column(a), Expr::Column(b)) | (Expr::StringLiteral(a), Expr::StringLiteral(b)) => {
            a == b
        }
        (Expr::IntegerLiteral(a), Expr::IntegerLiteral(b)) => a == b,
        (Expr::BoolLiteral(a), Expr::BoolLiteral(b)) => a == b,
        (Expr::Null, Expr::Null) => true,
        (Expr::Not { expr: a }, Expr::Not { expr: b }) => same(a, b),
        (
            Expr::Binary {
                left: a,
                op,
                right: b,
            },
            Expr::Binary {
                left: c,
                op: other,
                right: d,
            },
        ) => op == other && same(a, c) && same(b, d),
        (
            Expr::Case {
                operand: None,
                branches: a,
                else_expr: b,
            },
            Expr::Case {
                operand: None,
                branches: c,
                else_expr: d,
            },
        ) => {
            let ([(condition, value)], [(other_condition, other_value)]) =
                (a.as_slice(), c.as_slice())
            else {
                return false;
            };
            same(condition, other_condition)
                && same(value, other_value)
                && match (b, d) {
                    (None, None) => true,
                    (Some(a), Some(b)) => same(a, b),
                    _ => false,
                }
        }
        _ => false,
    }
}

impl Inputs {
    pub(super) fn prepare<E: Borrow<Expr>>(
        specs: &[Spec<E>],
        controls: &QueryExecutionControls,
    ) -> Self {
        let mut entries = [Entry::Barrier; MAX_SPECS];
        let mut shared = false;
        if (2..=MAX_SPECS).contains(&specs.len()) && !controls.pauses_aggregate_input() {
            let mut keys: [Option<Key<'_>>; MAX_SPECS] = std::array::from_fn(|_| None);
            for (index, spec) in specs.iter().enumerate() {
                keys[index] = key(spec);
                if keys[index].is_some() {
                    entries[index] = Entry::Single;
                }
            }
            for (index, first) in keys.iter().enumerate().take(specs.len()) {
                let Some(first) = first else { continue };
                if !matches!(entries[index], Entry::Single) {
                    continue;
                }
                for (other, next) in keys.iter().enumerate().skip(index + 1) {
                    let Some(next) = next else { break };
                    if same(first.expr, next.expr) {
                        entries[index] = Entry::Shared {
                            slot: index,
                            branch: first.branch,
                        };
                        entries[other] = Entry::Shared {
                            slot: index,
                            branch: next.branch,
                        };
                        shared = true;
                    }
                }
            }
        }
        let floor = if shared {
            entries
                .iter()
                .zip(specs)
                .filter(|(entry, _)| !matches!(entry, Entry::Barrier))
                .try_fold(0_usize, |peak, (_, spec)| {
                    let expression = TypedBatch::input_floor(spec.expression.as_ref()?.borrow())?;
                    let filter = spec
                        .filter
                        .as_ref()
                        .map(Borrow::borrow)
                        .map_or(Some(0), TypedBatch::input_floor)?;
                    Some(peak.max(expression).max(filter))
                })
        } else {
            None
        };
        Self { entries, floor }
    }

    pub(super) fn consume<E: Borrow<Expr>>(
        &self,
        specs: &mut [Spec<E>],
        batch: &TypedBatch,
        scope: predicate::Scope<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let Some(floor) = self.floor else {
            return ordinary(specs, batch, scope, controls);
        };
        if batch.len() == 0 {
            return ordinary(specs, batch, scope, controls);
        }
        let mut start = 0;
        while start < specs.len() {
            if matches!(self.entries[start], Entry::Barrier) {
                consume_spec(&mut specs[start], batch, scope, controls)?;
                start += 1;
                continue;
            }
            let end = self.entries[start..specs.len()]
                .iter()
                .position(|entry| matches!(entry, Entry::Barrier))
                .map_or(specs.len(), |offset| start + offset);
            let entries = &self.entries[start..end];
            let specs = &mut specs[start..end];
            if let Some(_memory) = admit(entries, specs, batch, scope, controls, floor) {
                let mut slots: [Option<IntegerMemo>; MAX_SPECS] = std::array::from_fn(|_| None);
                for (entry, spec) in entries.iter().zip(specs) {
                    if let Entry::Shared { slot, branch } = *entry {
                        let memo = slots[slot].get_or_insert_with(|| batch.input_memo());
                        let filtered;
                        let input = if let Some(filter) = &spec.filter {
                            filtered =
                                predicate::filter_batch(batch, filter.borrow(), scope, controls)?;
                            &filtered
                        } else {
                            batch
                        };
                        let expr = spec.expression.as_ref().expect("shared input").borrow();
                        memo.visit(input, controls, expr, scope.params, branch, |visit| {
                            fold_integer_visit(&mut spec.state, controls, visit)
                        })?;
                        check_controls(controls)?;
                    } else {
                        consume_spec(spec, batch, scope, controls)?;
                    }
                }
            } else {
                ordinary(specs, batch, scope, controls)?;
            }
            start = end;
        }
        Ok(())
    }
}

/// Leave room for the largest mandatory fold, including any selection.
/// Once a filter or input has run there is no replay or retry.
fn admit<E: Borrow<Expr>>(
    entries: &[Entry],
    specs: &[Spec<E>],
    batch: &TypedBatch,
    scope: predicate::Scope<'_>,
    controls: &QueryExecutionControls,
    floor: usize,
) -> Option<QueryMemoryReservation> {
    let mut used = [false; MAX_SPECS];
    let mut selection = 0;
    for (entry, spec) in entries.iter().zip(specs) {
        if let Entry::Shared { slot, .. } = *entry {
            used[slot] = true;
        }
        selection = selection.max(batch.input_selection_bytes(
            spec.expression.as_ref()?.borrow(),
            spec.filter.as_ref().map(Borrow::borrow),
            scope.params,
        )?);
    }
    let count = used.iter().filter(|slot| **slot).count();
    if count == 0 {
        return None;
    }
    let bytes = batch.input_memo_bytes()?.checked_mul(count)?;
    let workspace = floor.checked_add(selection)?;
    let tracker = controls.request_memory();
    if !tracker.has_headroom(bytes.checked_add(workspace)?) {
        return None;
    }
    let memory = controls.reserve_query_memory(bytes).ok()?;
    tracker.has_headroom(workspace).then_some(memory)
}

fn ordinary<E: Borrow<Expr>>(
    specs: &mut [Spec<E>],
    batch: &TypedBatch,
    scope: predicate::Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    for spec in specs {
        consume_spec(spec, batch, scope, controls)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn consume(
    specs: &mut [Spec],
    batch: &TypedBatch,
    scope: predicate::Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    Inputs::prepare(specs, controls).consume(specs, batch, scope, controls)
}
