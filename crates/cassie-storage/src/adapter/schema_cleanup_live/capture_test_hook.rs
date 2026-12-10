//! One-shot foreground cleanup capture for deterministic database lifecycle probes.

use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::Mutex;

use super::{LiveDatabaseOwner, Midge};

type Captures = HashMap<usize, Capture>;

struct Capture {
    retired_database: Option<String>,
    observer: Box<dyn FnOnce() + Send>,
}

fn captures() -> &'static Mutex<Captures> {
    static CAPTURES: OnceLock<Mutex<Captures>> = OnceLock::new();
    CAPTURES.get_or_init(Mutex::default)
}

struct CaptureGuard(usize);

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        captures().lock().remove(&self.0);
    }
}

impl Midge {
    /// Pauses the next live capture after the selected logical retirement, if supplied.
    ///
    /// # Panics
    ///
    /// Panics if this adapter already has a registered observer.
    #[doc(hidden)]
    pub fn observe_next_live_schema_cleanup_capture_for_test(
        &self,
        retired_database: Option<&str>,
        observer: impl FnOnce() + Send + 'static,
    ) -> impl Drop {
        let identity = std::ptr::from_ref(self) as usize;
        let previous = captures().lock().insert(
            identity,
            Capture {
                retired_database: retired_database.map(str::to_ascii_lowercase),
                observer: Box::new(observer),
            },
        );
        assert!(
            previous.is_none(),
            "a live cleanup capture is already installed"
        );
        CaptureGuard(identity)
    }
}

pub(super) fn observe_capture(midge: &Midge, owners: &[LiveDatabaseOwner]) {
    let identity = std::ptr::from_ref(midge) as usize;
    let capture = {
        let mut captures = captures().lock();
        let Some(capture) = captures.get(&identity) else {
            return;
        };
        if capture
            .retired_database
            .as_ref()
            .is_some_and(|name| owners.iter().any(|owner| &owner.name == name))
        {
            return;
        }
        captures.remove(&identity)
    };
    if let Some(capture) = capture {
        (capture.observer)();
    }
}
