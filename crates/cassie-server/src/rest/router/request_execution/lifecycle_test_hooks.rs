//! Deterministic scheduling of worker and HTTP deadline observations in tests.

use std::cell::RefCell;

use super::Instant;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use tokio::sync::oneshot;

type Before = Box<dyn FnOnce(&QueryCancellationHandle) -> Result<(), CassieError> + Send>;
type After = Box<dyn FnOnce(&QueryCancellationHandle) + Send>;

#[derive(Default)]
pub(in crate::rest::router) struct Probe {
    pub deadline: Option<Instant>,
    pub timer: Option<tokio::sync::oneshot::Receiver<()>>,
    pub before: Option<Before>,
    pub after: Option<After>,
}

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
    static CONNECTION_CLOSED: RefCell<Option<oneshot::Sender<()>>> = const { RefCell::new(None) };
}

pub(in crate::rest::router) fn arm(probe: Probe) {
    PROBE.with(|slot| assert!(slot.replace(Some(probe)).is_none()));
}

pub(super) fn take(operation: &str) -> Probe {
    if operation == "rest_admin_query_execute" {
        PROBE.with(|slot| slot.borrow_mut().take().unwrap_or_default())
    } else {
        Probe::default()
    }
}

pub(in crate::rest::router) fn observe_connection_close(closed: oneshot::Sender<()>) {
    CONNECTION_CLOSED.with(|slot| assert!(slot.replace(Some(closed)).is_none()));
}

pub(super) fn connection_closed() {
    if let Some(closed) = CONNECTION_CLOSED.with(|slot| slot.borrow_mut().take()) {
        closed.send(()).expect("observe the closed HTTP connection");
    }
}
