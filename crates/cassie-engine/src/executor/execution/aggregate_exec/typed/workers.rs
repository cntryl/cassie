//! Bounded streaming waves; each worker owns one contiguous input batch.
use super::grouped::{Groups, Shape};
use super::{consume, consume_spec, Spec, State};
use crate::app::Cassie;
use crate::executor::batch::DEFAULT_BATCH_SIZE;
use crate::executor::retained_memory::{add, mul};
use crate::executor::scan::{Partitioning, TypedScanStream};
use crate::executor::typed_batch::{check_controls, TypedBatch};
use crate::executor::QueryError;
use crate::planner::logical::LogicalPlan;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::Expr;
use crate::types::Value;
use std::mem::size_of;

pub(super) struct Diagnostics {
    pub(super) workers: usize,
    pub(super) partitions: usize,
    pub(super) rows: usize,
    pub(super) fallback: &'static str,
}
struct Partial {
    states: Vec<State>,
    _memory: QueryMemoryReservation,
}

pub(super) fn consume_stream(
    cassie: &Cassie,
    stream: &mut TypedScanStream<'_>,
    specs: &mut [Spec],
    predicate: Option<&crate::sql::ast::Expr>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Diagnostics, QueryError> {
    let requested = cassie.runtime.limits().parallel_aggregation_workers.max(1);
    let mut vector_label = None;
    match stream.partitioning(requested)? {
        Some(Partitioning::Parallel(scan)) => {
            return super::vector_waves::consume_ungrouped(
                &scan, specs, predicate, params, controls,
            );
        }
        // A column-vector scan that stays serial is not also folded in waves.
        Some(Partitioning::Serial(label)) => vector_label = Some(label),
        None => {}
    }
    let legal = specs.iter().all(|spec| spec.merge_safe);
    let guard = (legal && requested > 1 && vector_label.is_none())
        .then(|| cassie.runtime.try_acquire_operator_workers(requested))
        .flatten();
    let workers = match &guard {
        Some(guard) => guard.workers(),
        None => 1,
    };
    let fallback = if let Some(label) = vector_label.filter(|_| requested > 1) {
        label
    } else if !legal {
        "typed-row-order-fold"
    } else if requested == 1 {
        "typed-worker-limit-one"
    } else if guard.is_none() {
        "typed-worker-budget"
    } else {
        "typed-small-input"
    };
    let _wave_memory = controls.reserve_query_memory(wave_bytes::<Partial>(workers)?)?;
    let mut diagnostic = Diagnostics {
        workers: 1,
        partitions: 0,
        rows: 0,
        fallback,
    };
    loop {
        let wave = read_wave(
            stream,
            workers,
            predicate,
            params,
            controls,
            &mut diagnostic,
        )?;
        if wave.is_empty() {
            break;
        }
        if wave.len() == 1 {
            for spec in &mut *specs {
                consume_spec(spec, &wave[0], params, controls)?;
            }
        } else {
            merge_wave(specs, wave, controls)?;
        }
        #[cfg(test)]
        cancel_after_completed_wave();
    }
    check_controls(controls)?;
    Ok(diagnostic)
}

pub(super) fn consume_grouped(
    cassie: &Cassie,
    stream: &mut TypedScanStream<'_>,
    shape: &Shape,
    groups: &mut Groups,
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Diagnostics, QueryError> {
    let requested = cassie.runtime.limits().parallel_aggregation_workers.max(1);
    let legal = shape.ordered_row_merge_safe();
    let guard = (legal && requested > 1)
        .then(|| cassie.runtime.try_acquire_operator_workers(requested))
        .flatten();
    let mut fallback = if !legal {
        "typed-row-order-fold"
    } else if requested == 1 {
        "typed-worker-limit-one"
    } else if guard.is_none() {
        "typed-worker-budget"
    } else {
        "typed-small-input"
    };
    // A single look-ahead batch is the existing typed dispatch floor.
    // If there is no room for that floor per lane, stream serially before
    // advancing the cursor. Each actual batch and local group remains governed.
    let mut workers = match &guard {
        Some(guard) => guard.workers(),
        None => 1,
    };
    let minimum = add(
        wave_bytes::<Groups>(workers)?,
        mul(
            workers,
            add(
                mul(DEFAULT_BATCH_SIZE, size_of::<Value>())?,
                shape.group_fixed_bytes()?,
            )?,
        )?,
    )?;
    let guard = if workers > 1
        && controls
            .query_memory_budget_bytes
            .saturating_sub(controls.current_query_memory_bytes())
            < minimum
    {
        workers = 1;
        fallback = "typed-worker-memory";
        None
    } else {
        guard
    };
    let _guard = guard;
    let _wave_memory = controls.reserve_query_memory(wave_bytes::<Groups>(workers)?)?;
    let mut diagnostic = Diagnostics {
        workers: 1,
        partitions: 0,
        rows: 0,
        fallback,
    };
    loop {
        let wave = read_wave(
            stream,
            workers,
            plan.filter.as_ref(),
            params,
            controls,
            &mut diagnostic,
        )?;
        match wave.as_slice() {
            [] => break,
            [batch] => shape.fold(batch, groups, params, controls)?,
            _ => {
                let partials = fold_wave(wave, |batch| {
                    let mut local = Groups::new(controls)?;
                    shape.fold(&batch, &mut local, params, controls)?;
                    Ok(local)
                });
                for partial in partials {
                    shape.merge(groups, partial?, controls)?;
                }
            }
        }
        #[cfg(test)]
        cancel_after_completed_wave();
    }
    check_controls(controls)?;
    Ok(diagnostic)
}

fn wave_bytes<T>(workers: usize) -> Result<usize, QueryError> {
    Ok(mul(
        workers,
        add(
            size_of::<TypedBatch>(),
            add(
                size_of::<std::thread::ScopedJoinHandle<'_, Result<T, QueryError>>>(),
                size_of::<Result<T, QueryError>>(),
            )?,
        )?,
    )?)
}

fn read_wave(
    stream: &mut TypedScanStream<'_>,
    workers: usize,
    predicate: Option<&Expr>,
    params: &[Value],
    controls: &QueryExecutionControls,
    diagnostic: &mut Diagnostics,
) -> Result<Vec<TypedBatch>, QueryError> {
    let mut wave = Vec::with_capacity(workers);
    for _ in 0..workers {
        let Some(batch) = stream.next_batch_bounded(DEFAULT_BATCH_SIZE)? else {
            break;
        };
        let batch = super::predicate::apply(batch, predicate, params, controls)?;
        diagnostic.rows = diagnostic
            .rows
            .checked_add(batch.len())
            .ok_or_else(|| QueryError::General("typed aggregate row count overflow".to_owned()))?;
        wave.push(batch);
    }
    diagnostic.workers = diagnostic.workers.max(wave.len());
    diagnostic.partitions = add(diagnostic.partitions, wave.len())?;
    Ok(wave)
}

fn fold_wave<T: Send>(
    wave: Vec<TypedBatch>,
    fold: impl Fn(TypedBatch) -> Result<T, QueryError> + Sync,
) -> Vec<Result<T, QueryError>> {
    std::thread::scope(|scope| {
        let fold = &fold;
        let handles = wave
            .into_iter()
            .map(|batch| scope.spawn(move || fold(batch)))
            .collect::<Vec<_>>();
        // Join in source order and await every owner before returning any failure.
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| QueryError::General("typed aggregate worker panicked".to_owned()))
                    .and_then(|result| result)
            })
            .collect()
    })
}

fn merge_wave(
    specs: &mut [Spec],
    wave: Vec<TypedBatch>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let partials = fold_wave(wave, |batch| fold_partition(specs, batch, controls));
    for partial in partials {
        let partial = partial?;
        for (spec, later) in specs.iter_mut().zip(&partial.states) {
            check_controls(controls)?;
            spec.state.merge_ordered(later)?;
        }
    }
    Ok(())
}
fn fold_partition(
    specs: &[Spec],
    batch: TypedBatch,
    controls: &QueryExecutionControls,
) -> Result<Partial, QueryError> {
    let memory = controls.reserve_query_memory(mul(specs.len(), size_of::<State>())?)?;
    let mut states = specs
        .iter()
        .map(|spec| spec.state.empty_partial())
        .collect::<Vec<_>>();
    for (state, spec) in states.iter_mut().zip(specs) {
        consume(state, spec.column, &batch, controls)?;
    }
    // The worker owns its source batch until every local fold completes.
    // Release that owner before handing the partial to the parent; errors drop it via RAII.
    drop(batch);
    Ok(Partial {
        states,
        _memory: memory,
    })
}

#[cfg(test)]
thread_local! {
    static CANCEL_AFTER_WAVE: std::cell::RefCell<Option<crate::runtime::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(super) struct WaveCancellationProbe;
#[cfg(test)]
impl WaveCancellationProbe {
    pub(super) fn arm(handle: crate::runtime::QueryCancellationHandle) -> Self {
        CANCEL_AFTER_WAVE.with(|slot| {
            assert!(slot.borrow().is_none(), "wave probes must not nest");
            slot.replace(Some(handle));
        });
        Self
    }
}
#[cfg(test)]
impl Drop for WaveCancellationProbe {
    fn drop(&mut self) {
        CANCEL_AFTER_WAVE.with(|slot| slot.borrow_mut().take());
    }
}
#[cfg(test)]
pub(super) fn cancel_after_completed_wave() {
    if let Some(handle) = CANCEL_AFTER_WAVE.with(|slot| slot.borrow_mut().take()) {
        handle.cancel();
    }
}
