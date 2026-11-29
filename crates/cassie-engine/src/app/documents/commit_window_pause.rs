//! Thread-local test pause between a document's storage commit and its metadata refresh.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

type Channels = (SyncSender<()>, Receiver<()>);

thread_local! {
    static PAUSE: RefCell<Option<Channels>> = const { RefCell::new(None) };
}

/// Arm the calling thread's next document write to pause after storage commit.
pub(crate) fn arm(staged: SyncSender<()>, resume: Receiver<()>) {
    PAUSE.with(|pause| *pause.borrow_mut() = Some((staged, resume)));
}

/// Signal the observer and wait for it to resume, once, when armed on this thread.
pub(super) fn reach() {
    let channels = PAUSE.with(|pause| pause.borrow_mut().take());
    if let Some((staged, resume)) = channels {
        if staged.send(()).is_ok() {
            let _ = resume.recv_timeout(Duration::from_secs(10));
        }
    }
}
