//! Test-only counts at the actual native CASE and arithmetic evaluators.
use std::cell::Cell;

#[derive(Clone, Copy, Default)]
pub(crate) struct Work {
    pub(crate) cases: usize,
    pub(crate) arithmetic: usize,
    pub(crate) chunks: usize,
    pub(crate) folds: usize,
    pub(crate) tables: usize,
}

thread_local! {
    static WORK: Cell<Work> = const { Cell::new(Work {
        cases: 0, arithmetic: 0, chunks: 0, folds: 0, tables: 0,
    }) };
}

pub(super) fn record(update: impl FnOnce(&mut Work)) {
    WORK.with(|slot| {
        let mut work = slot.get();
        update(&mut work);
        slot.set(work);
    });
}

pub(crate) fn take() -> Work {
    WORK.with(|slot| slot.take())
}

pub(crate) fn record_fold() {
    record(|work| work.folds += 1);
}
