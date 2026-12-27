//! What the connection that runs on a thread waits for, for `pg_stat_activity`.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::Arc;

thread_local! {
    static CURRENT: RefCell<Option<Arc<BackendWait>>> = const { RefCell::new(None) };
}

/// A wait inside the server that another session can cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitKind {
    /// Every query worker is busy.
    QueryWorker = 1,
    /// Another statement writes the table.
    TableGate = 2,
    /// A schema change publishes the catalog.
    CatalogPublication = 3,
    /// Storage holds writes back until a flush has caught up.
    StorageWrite = 4,
}

impl WaitKind {
    /// `wait_event_type` and `wait_event`.
    #[must_use]
    pub const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::QueryWorker => ("Extension", "QueryWorker"),
            Self::TableGate => ("Lock", "relation"),
            Self::CatalogPublication => ("Lock", "object"),
            Self::StorageWrite => ("IO", "StorageWriteStall"),
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::QueryWorker),
            2 => Some(Self::TableGate),
            3 => Some(Self::CatalogPublication),
            4 => Some(Self::StorageWrite),
            _ => None,
        }
    }
}

/// The process id of a connection and its current wait.
#[derive(Debug, Default)]
pub struct BackendWait {
    process_id: AtomicI32,
    kind: AtomicU8,
}

impl BackendWait {
    pub fn set_process_id(&self, process_id: i32) {
        self.process_id.store(process_id, Ordering::Relaxed);
    }

    #[must_use]
    pub fn process_id(&self) -> i32 {
        self.process_id.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn current(&self) -> Option<WaitKind> {
        WaitKind::from_code(self.kind.load(Ordering::Relaxed))
    }

    /// Shows `kind` until the guard is dropped.
    #[must_use]
    pub fn begin(self: &Arc<Self>, kind: WaitKind) -> WaitGuard {
        WaitGuard {
            previous: self.kind.swap(kind as u8, Ordering::Relaxed),
            backend: Some(Arc::clone(self)),
        }
    }
}

/// Ends a wait.
pub struct WaitGuard {
    backend: Option<Arc<BackendWait>>,
    previous: u8,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(backend) = &self.backend {
            backend.kind.store(self.previous, Ordering::Relaxed);
        }
    }
}

/// Names the connection whose statement runs on this thread.
pub struct BackendScope {
    previous: Option<Arc<BackendWait>>,
    _thread_bound: PhantomData<*const ()>,
}

impl BackendScope {
    #[must_use]
    pub fn enter(backend: Arc<BackendWait>) -> Self {
        Self {
            previous: CURRENT.with_borrow_mut(|current| current.replace(backend)),
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for BackendScope {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|current| *current = self.previous.take());
    }
}

/// The process id of the connection on this thread, if it has one.
#[must_use]
pub fn current_process_id() -> Option<i32> {
    CURRENT.with_borrow(|current| {
        current
            .as_ref()
            .map(|backend| backend.process_id())
            .filter(|process_id| *process_id > 0)
    })
}

/// Shows `kind` for the connection on this thread until the guard is dropped.
#[must_use]
pub fn wait(kind: WaitKind) -> WaitGuard {
    CURRENT.with_borrow(|current| {
        current.as_ref().map_or(
            WaitGuard {
                backend: None,
                previous: 0,
            },
            |backend| backend.begin(kind),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{current_process_id, wait, BackendScope, BackendWait, WaitKind};
    use std::sync::Arc;

    /// Refs #2073.
    #[test]
    fn should_show_a_wait_only_while_it_lasts() {
        // Arrange
        let backend = Arc::new(BackendWait::default());
        backend.set_process_id(7);

        // Act
        let scope = BackendScope::enter(Arc::clone(&backend));
        let inside = current_process_id();
        let outer = wait(WaitKind::CatalogPublication);
        let inner = wait(WaitKind::TableGate);
        let nested = backend.current();
        drop(inner);
        let after_inner = backend.current();
        drop(outer);
        let after_outer = backend.current();
        drop(scope);

        // Assert
        assert_eq!(inside, Some(7));
        assert_eq!(nested, Some(WaitKind::TableGate));
        assert_eq!(after_inner, Some(WaitKind::CatalogPublication));
        assert_eq!(after_outer, None);
        assert_eq!(current_process_id(), None);
    }
}
