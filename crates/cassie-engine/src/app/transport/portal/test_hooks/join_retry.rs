//! One private-output memory refusal for a selected wire fixture's next join.

use std::cell::{Cell, RefCell};
use std::collections::{hash_map::Entry, HashMap};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use crate::app::Cassie;
use crate::runtime::RuntimeState;

/// Observations from the same request's private attempt and retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinRetryEvent {
    Refused {
        private_rows: usize,
        refusals: usize,
    },
    Retry {
        refusals: usize,
    },
}

type Action = Box<dyn FnMut(JoinRetryEvent) + Send>;
type Pending = Mutex<HashMap<usize, Option<Action>>>;

fn pending() -> &'static Pending {
    static PENDING: OnceLock<Pending> = OnceLock::new();
    PENDING.get_or_init(Mutex::default)
}

/// Withdraws a fixture's unused probe on test exit.
pub struct JoinRetryArm(Weak<RuntimeState>);

impl Drop for JoinRetryArm {
    fn drop(&mut self) {
        pending()
            .lock()
            .expect("join retry registry")
            .remove(&(self.0.as_ptr() as usize));
    }
}

/// Observes one forced memory refusal and every retry on the selected join.
/// The action runs on the query worker.
/// # Panics
/// Panics if the instance already has an armed probe or the registry is poisoned.
#[must_use]
pub fn at_next_join_retry(
    cassie: &Cassie,
    action: impl FnMut(JoinRetryEvent) + Send + 'static,
) -> JoinRetryArm {
    let owner = Arc::downgrade(cassie.runtime());
    let installed = match pending()
        .lock()
        .expect("join retry registry")
        .entry(owner.as_ptr() as usize)
    {
        Entry::Vacant(entry) => {
            entry.insert(Some(Box::new(action)));
            true
        }
        Entry::Occupied(_) => false,
    };
    assert!(installed, "one join retry probe per instance");
    JoinRetryArm(owner)
}

pub(crate) struct JoinRetryProbe {
    action: RefCell<Action>,
    injected: Cell<bool>,
}

pub(crate) fn take_join_retry_probe(cassie: &Cassie) -> Option<JoinRetryProbe> {
    let action = pending()
        .lock()
        .expect("join retry registry")
        .get_mut(&(Arc::as_ptr(cassie.runtime()) as usize))?
        .take()?;
    Some(JoinRetryProbe {
        action: RefCell::new(action),
        injected: Cell::new(false),
    })
}

impl JoinRetryProbe {
    pub(crate) fn before_next_row(
        &self,
        controls: &QueryExecutionControls,
        private_rows: usize,
    ) -> Result<(), CassieError> {
        if private_rows == 0 || self.injected.replace(true) {
            return Ok(());
        }
        controls.check_interruption()?;
        let memory = controls.request_memory();
        let bytes = memory
            .budget()
            .checked_add(1)
            .expect("finite fixture budget");
        let result = controls.reserve_query_memory(bytes).map(drop);
        if result.is_err() {
            self.action.borrow_mut()(JoinRetryEvent::Refused {
                private_rows,
                refusals: memory.budget_refusal_revision(),
            });
        }
        result
    }

    pub(crate) fn before_retry(&self, controls: &QueryExecutionControls) {
        self.action.borrow_mut()(JoinRetryEvent::Retry {
            refusals: controls.request_memory().budget_refusal_revision(),
        });
    }
}
