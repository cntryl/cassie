//! The engine's statement read binding, carried opaquely by request controls.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// A statement's bound data read, owned by the engine.
///
/// Subsystems pass it through unchanged; only the engine, which creates it,
/// recovers the concrete binding.
#[derive(Clone)]
pub struct StatementReadOwner(Arc<StatementReadBinding>);

#[derive(Clone)]
struct StatementReadBinding(Arc<dyn Any + Send + Sync>);

impl StatementReadOwner {
    #[must_use]
    pub fn new<T: Any + Send + Sync>(owner: Arc<T>) -> Self {
        Self(Arc::new(StatementReadBinding(Arc::new(owner))))
    }

    /// Borrows the shared binding when it has the given concrete type.
    #[must_use]
    pub fn downcast_ref<T: Any + Send + Sync>(&self) -> Option<&Arc<T>> {
        self.0 .0.downcast_ref()
    }

    /// Whether both handles name the same binding.
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0 .0, &other.0 .0)
    }
}

impl fmt::Debug for StatementReadOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StatementReadOwner")
    }
}
