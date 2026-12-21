use std::alloc::{Layout, LayoutError};
use std::collections::HashMap;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// A typed, shared catalog map with private synchronization.
#[doc(hidden)]
pub struct CatalogMap<T> {
    entries: Arc<RwLock<HashMap<String, T>>>,
}

impl<T> Clone for CatalogMap<T> {
    fn clone(&self) -> Self {
        Self {
            entries: Arc::clone(&self.entries),
        }
    }
}

impl<T> Default for CatalogMap<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for CatalogMap<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entries.try_read() {
            Some(entries) => formatter.debug_map().entries(entries.iter()).finish(),
            None => formatter.write_str("<locked>"),
        }
    }
}

impl<T> CatalogMap<T> {
    /// Creates an empty shared map.
    #[must_use]
    pub fn new() -> Self {
        Self::from_map(HashMap::new())
    }

    /// Creates a shared map with the supplied entries.
    #[must_use]
    pub fn from_map(entries: HashMap<String, T>) -> Self {
        Self {
            entries: Arc::new(RwLock::new(entries)),
        }
    }

    /// Whether both handles share one backing allocation.
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }

    /// Borrows the entries for reading while keeping the lock private.
    #[must_use]
    pub fn read(&self) -> CatalogMapReadGuard<'_, T> {
        CatalogMapReadGuard(self.entries.read())
    }

    /// Borrows the entries for mutation while keeping the lock private.
    #[must_use]
    pub fn write(&self) -> CatalogMapWriteGuard<'_, T> {
        CatalogMapWriteGuard(self.entries.write())
    }

    /// Attempts to borrow the entries for reading without waiting.
    #[must_use]
    pub fn try_read(&self) -> Option<CatalogMapReadGuard<'_, T>> {
        self.entries.try_read().map(CatalogMapReadGuard)
    }

    /// Attempts to borrow the entries for reading for at most `timeout`.
    #[must_use]
    pub fn try_read_for(&self, timeout: Duration) -> Option<CatalogMapReadGuard<'_, T>> {
        self.entries.try_read_for(timeout).map(CatalogMapReadGuard)
    }

    /// Attempts to borrow the entries for mutation without waiting.
    #[must_use]
    pub fn try_write(&self) -> Option<CatalogMapWriteGuard<'_, T>> {
        self.entries.try_write().map(CatalogMapWriteGuard)
    }

    /// Clones the entries into an independent lock owner.
    #[must_use]
    pub fn detached_clone(&self) -> Self
    where
        T: Clone,
    {
        Self::from_map(self.cloned_entries())
    }

    /// Clones the map entries for a detached snapshot owner.
    #[must_use]
    pub fn cloned_entries(&self) -> HashMap<String, T>
    where
        T: Clone,
    {
        self.read().clone()
    }

    /// Reports whether two handles refer to the same map backing.
    #[must_use]
    pub fn shares_backing_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }

    /// Returns a weak handle for observing the backing allocation's lifetime.
    #[must_use]
    pub fn downgrade(&self) -> CatalogMapWeak<T> {
        CatalogMapWeak {
            entries: Arc::downgrade(&self.entries),
        }
    }

    /// Returns an opaque identity for this map backing.
    #[must_use]
    pub fn backing_identity(&self) -> *const () {
        Arc::as_ptr(&self.entries).cast()
    }

    /// Returns the byte layout used by this map's retained Arc allocation.
    ///
    /// The layout includes the two-word Arc header and the lock/map backing,
    /// matching the snapshot charge used before this wrapper owned the map.
    ///
    /// # Errors
    /// Returns a layout error if the combined allocation size overflows.
    pub fn retained_allocation_bytes() -> Result<usize, LayoutError> {
        Layout::new::<[usize; 2]>()
            .extend(Layout::new::<RwLock<HashMap<String, T>>>())
            .map(|(layout, _)| layout.pad_to_align().size())
    }
}

/// A weak handle to a [`CatalogMap`] backing allocation.
#[doc(hidden)]
pub struct CatalogMapWeak<T> {
    entries: Weak<RwLock<HashMap<String, T>>>,
}

impl<T> CatalogMapWeak<T> {
    /// Returns a map handle while the backing allocation is still retained.
    #[must_use]
    pub fn upgrade(&self) -> Option<CatalogMap<T>> {
        self.entries.upgrade().map(|entries| CatalogMap { entries })
    }
}

/// A read guard for a [`CatalogMap`].
#[doc(hidden)]
pub struct CatalogMapReadGuard<'a, T>(RwLockReadGuard<'a, HashMap<String, T>>);

impl<T> Deref for CatalogMapReadGuard<'_, T> {
    type Target = HashMap<String, T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A write guard for a [`CatalogMap`].
#[doc(hidden)]
pub struct CatalogMapWriteGuard<'a, T>(RwLockWriteGuard<'a, HashMap<String, T>>);

impl<T> Deref for CatalogMapWriteGuard<'_, T> {
    type Target = HashMap<String, T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for CatalogMapWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
