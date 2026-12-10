//! A synchronized handoff after a real fitting refusal and before native open.

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use tokio::sync::oneshot;

use crate::app::Cassie;
use crate::runtime::RuntimeState;

struct Pause {
    entered: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

fn pending() -> &'static Mutex<HashMap<usize, Pause>> {
    static PENDING: OnceLock<Mutex<HashMap<usize, Pause>>> = OnceLock::new();
    PENDING.get_or_init(Mutex::default)
}

/// Holds the selected blocking retry while the wire fixture commits independently.
#[doc(hidden)]
pub struct SortRetryPause {
    owner: Weak<RuntimeState>,
    entered: oneshot::Receiver<()>,
    resume: Option<mpsc::SyncSender<()>>,
}

impl SortRetryPause {
    /// # Panics
    /// Panics if the selected fitting retry does not reach its observation.
    pub async fn wait(&mut self) {
        (&mut self.entered)
            .await
            .expect("fitting retry reached its pause");
    }

    /// # Panics
    /// Panics if the selected retry is already released.
    pub fn release(&mut self) {
        self.resume
            .take()
            .expect("one fitting retry release")
            .send(())
            .expect("release fitting retry");
    }
}

impl Drop for SortRetryPause {
    fn drop(&mut self) {
        pending()
            .lock()
            .unwrap()
            .remove(&(self.owner.as_ptr() as usize));
    }
}

/// Selects one retry on this instance.
///
/// # Panics
/// Panics if a retry is already selected on this instance.
#[must_use]
pub fn pause_before_sort_retry(cassie: &Cassie) -> SortRetryPause {
    let owner = Arc::downgrade(cassie.runtime());
    let (entered, observed) = oneshot::channel();
    let (resume, released) = mpsc::sync_channel(1);
    assert!(pending()
        .lock()
        .unwrap()
        .insert(
            owner.as_ptr() as usize,
            Pause {
                entered,
                resume: released
            },
        )
        .is_none());
    SortRetryPause {
        owner,
        entered: observed,
        resume: Some(resume),
    }
}

pub(crate) fn after_fitting_refusal(cassie: &Cassie) {
    let pause = pending()
        .lock()
        .unwrap()
        .remove(&(Arc::as_ptr(cassie.runtime()) as usize));
    if let Some(pause) = pause {
        if pause.entered.send(()).is_ok() {
            let _ = pause.resume.recv_timeout(Duration::from_secs(20));
        }
    }
}
