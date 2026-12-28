//! Pull execution of two-dimension grouped reports.
//! The ordinary star path still owns admission, snapshot and dimension setup.
use super::super::grouped::consume_batches;
use super::{qualify, HashJoinBuild, Relation, SourceExecutionEnv, TypedBatch, TypedScanStream};
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::operator::{Demand, InnerJoin, Operator, Scan};
use crate::executor::QueryError;
use crate::types::semantic_index::KeyedSet;

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
#[derive(Clone, Copy, Default)]
pub(in super::super) struct Work {
    active: bool,
    pub(in super::super) joined_rows: usize,
    pub(in super::super) groups: usize,
    pub(in super::super) group_bytes: usize,
    pub(in super::super) compiled: usize,
    pub(in super::super) retained_joined_rows: usize,
}

#[cfg(test)]
thread_local! {
    static CALLBACK: Cell<bool> = const { Cell::new(false) };
    static PROBE: Cell<Option<Work>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(in super::super) fn callback<T>(query: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CALLBACK.set(false);
        }
    }
    assert!(!CALLBACK.replace(true));
    let _reset = Reset;
    query()
}

#[cfg(test)]
pub(in super::super) fn observe<T>(query: impl FnOnce() -> T) -> (T, Work) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PROBE.set(None);
        }
    }
    assert!(PROBE.replace(Some(Work::default())).is_none());
    let _reset = Reset;
    let result = query();
    (result, PROBE.take().unwrap())
}

#[cfg(test)]
pub(super) fn enabled() -> bool {
    !CALLBACK.get()
}

#[cfg(not(test))]
pub(super) const fn enabled() -> bool {
    true
}

#[cfg(test)]
pub(in super::super) fn complete(groups: usize, group_bytes: usize, compiled: usize) {
    if let Some(mut work) = PROBE.get().filter(|work| work.active) {
        work.groups = groups;
        work.group_bytes = group_bytes;
        work.compiled = compiled;
        PROBE.set(Some(work));
    }
}

struct Qualified<'a, 'p, 's> {
    input: Scan<'s>,
    relation: &'a Relation<'p>,
    env: &'a SourceExecutionEnv<'a>,
}

impl Operator for Qualified<'_, '_, '_> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        self.input
            .next_batch(demand)?
            .map(|batch| qualify(self.env, &batch, self.relation))
            .transpose()
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}

pub(super) fn run(
    env: &SourceExecutionEnv<'_>,
    fact: TypedScanStream<'_>,
    relation: &Relation<'_>,
    builds: &[(HashJoinBuild<'_>, &str)],
    seen: &mut Option<&mut [KeyedSet<i64>]>,
    leaf: &mut dyn FnMut(&TypedBatch) -> Result<(), QueryError>,
) -> Result<bool, QueryError> {
    let [(first, first_key), (second, second_key)] = builds else {
        return Ok(false);
    };
    let input = Qualified {
        input: Scan::new(fact),
        env,
        relation,
    };
    let (first_seen, second_seen) = match seen.take() {
        None => (None, None),
        Some([last]) => (None, Some(last)),
        Some([first, last]) => (Some(first), Some(last)),
        Some(_) => unreachable!("two-edge DISTINCT has one or two probe sets"),
    };
    let mut first = InnerJoin::new(input, first, first_key);
    if let Some(seen) = first_seen {
        first = first.distinct(env.controls, seen);
    }
    let mut joined = InnerJoin::new(first, second, second_key);
    if let Some(seen) = second_seen {
        joined = joined.distinct(env.controls, seen);
    }
    #[cfg(test)]
    let mut work = PROBE.get();
    consume_batches(&mut joined, |batch| {
        leaf(batch)?;
        #[cfg(test)]
        if let Some(work) = work.as_mut() {
            work.joined_rows = work.joined_rows.saturating_add(batch.len());
            if batch.retained_by_consumer() {
                work.retained_joined_rows = work.retained_joined_rows.saturating_add(batch.len());
            }
        }
        Ok(())
    })?;
    env.controls.check_interruption()?;
    relation.record_scan(env, joined.source_rows());
    #[cfg(test)]
    if let Some(mut work) = work {
        work.active = true;
        PROBE.set(Some(work));
    }
    Ok(true)
}
