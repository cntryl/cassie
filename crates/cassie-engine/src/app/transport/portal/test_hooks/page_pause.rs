//! Holds one cursor page between the start of its statement and its read.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use cassie_runtime::controls::QueryExecutionControls;

use crate::app::Cassie;

type Action = Box<dyn FnOnce(&QueryExecutionControls) + Send>;

fn armed() -> &'static Mutex<HashMap<usize, Action>> {
    static ARMED: OnceLock<Mutex<HashMap<usize, Action>>> = OnceLock::new();
    ARMED.get_or_init(Mutex::default)
}

/// Runs `action` with the controls of the next cursor page of this instance,
/// before that page reads.
///
/// # Panics
/// Panics if the hook registry is poisoned.
pub fn at_next_cursor_page(
    cassie: &Cassie,
    action: impl FnOnce(&QueryExecutionControls) + Send + 'static,
) {
    armed()
        .lock()
        .expect("cursor page hooks")
        .insert(Arc::as_ptr(cassie.runtime()) as usize, Box::new(action));
}

pub(crate) fn before_cursor_page(cassie: &Cassie, controls: &QueryExecutionControls) {
    let action = armed()
        .lock()
        .expect("cursor page hooks")
        .remove(&(Arc::as_ptr(cassie.runtime()) as usize));
    if let Some(action) = action {
        action(controls);
    }
}
