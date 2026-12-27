//! Scoped observation of the rollup refresh running on the installing worker.

use std::cell::Cell;

/// The boundary immediately before the named publication action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RollupPublicationCheckpoint {
    OutputGate,
    ReplaceOutput,
    ReadyMetadata,
}

type Observer = Box<dyn FnMut(RollupPublicationCheckpoint, u64)>;

thread_local! {
    static OBSERVER: Cell<Option<Observer>> = const { Cell::new(None) };
}

/// Observes refresh publication on the calling thread until that worker exits.
#[doc(hidden)]
pub fn set_rollup_publication_observer(
    observer: impl FnMut(RollupPublicationCheckpoint, u64) + 'static,
) {
    OBSERVER.set(Some(Box::new(observer)));
}

pub(crate) fn observe_rollup_publication(checkpoint: RollupPublicationCheckpoint, generation: u64) {
    if let Some(mut observer) = OBSERVER.take() {
        observer(checkpoint, generation);
        OBSERVER.set(Some(observer));
    }
}
