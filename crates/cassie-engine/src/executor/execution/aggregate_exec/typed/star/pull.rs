//! Differential-only execution of two-dimension grouped reports.
//! The ordinary star path still owns admission, snapshot and dimension setup.
use super::super::grouped::consume_batches;
use super::{qualify, HashJoinBuild, Relation, SourceExecutionEnv, TypedBatch, TypedScanStream};
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::operator::{Demand, InnerJoin, Operator, Scan};
use crate::executor::QueryError;
use std::cell::Cell;

#[derive(Clone, Copy, Default)]
pub(in super::super) struct Work {
    active: bool,
    pub(in super::super) joined_rows: usize,
    pub(in super::super) groups: usize,
    pub(in super::super) group_bytes: usize,
    pub(in super::super) compiled: usize,
    pub(in super::super) retained_joined_rows: usize,
}

thread_local! {
    static PROBE: Cell<Option<Work>> = const { Cell::new(None) };
}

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

pub(in super::super) fn enabled() -> bool {
    PROBE.get().is_some()
}

pub(in super::super) fn active() -> bool {
    PROBE.get().is_some_and(|work| work.active)
}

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
    let first = InnerJoin::new(input, first, first_key);
    let mut joined = InnerJoin::new(first, second, second_key);
    let mut work = PROBE.get().expect("active comparison");
    work.active = true;
    PROBE.set(Some(work));
    consume_batches(&mut joined, |batch| {
        leaf(batch)?;
        work.joined_rows = work.joined_rows.saturating_add(batch.len());
        if batch.retained_by_consumer() {
            work.retained_joined_rows = work.retained_joined_rows.saturating_add(batch.len());
        }
        Ok(())
    })?;
    env.controls.check_interruption()?;
    relation.record_scan(env, joined.source_rows());
    PROBE.set(Some(work));
    Ok(true)
}
