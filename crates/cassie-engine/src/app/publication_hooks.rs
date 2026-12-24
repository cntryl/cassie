//! One-shot interruption of a statement around its publication, for tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use cassie_runtime::controls::QueryExecutionControls;

use super::Cassie;

/// Where in a write an armed action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PublicationPoint {
    /// The rows are staged and nothing is stored yet.
    Before,
    /// The change is stored and the statement has not answered yet.
    After,
}

type Action = Box<dyn FnOnce(&mut QueryExecutionControls) + Send>;
type Armed = HashMap<(usize, PublicationPoint), Action>;

fn armed() -> MutexGuard<'static, Armed> {
    static ARMED: OnceLock<Mutex<Armed>> = OnceLock::new();
    ARMED
        .get_or_init(Mutex::default)
        .lock()
        .expect("publication hooks")
}

fn instance(cassie: &Cassie) -> usize {
    Arc::as_ptr(cassie.runtime()) as usize
}

/// Runs `action` once, when the next write of this instance reaches `point`.
/// The action gets the controls the statement goes on with.
///
/// # Panics
/// Panics if another test thread panicked while it held the registry.
pub fn at_next_publication(
    cassie: &Cassie,
    point: PublicationPoint,
    action: impl FnOnce(&mut QueryExecutionControls) + Send + 'static,
) {
    armed().insert((instance(cassie), point), Box::new(action));
}

/// Runs what is armed for `point` and returns the controls to go on with.
pub(super) fn reach(
    cassie: &Cassie,
    point: PublicationPoint,
    controls: &QueryExecutionControls,
) -> QueryExecutionControls {
    let mut controls = controls.clone();
    let action = armed().remove(&(instance(cassie), point));
    if let Some(action) = action {
        action(&mut controls);
    }
    controls
}
