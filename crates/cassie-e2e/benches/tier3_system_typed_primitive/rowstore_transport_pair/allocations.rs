//! Untimed Rust allocation requests on all threads of the isolated benchmark process.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use serde::Serialize;

#[global_allocator]
static ALLOCATOR: DiagnosticAllocator = DiagnosticAllocator;

struct DiagnosticAllocator;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static NEXT_CAPTURE: AtomicUsize = AtomicUsize::new(1);
static COUNTS: Mutex<Option<(usize, Counts)>> = Mutex::new(None);

#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct Counts {
    allocation_requests: usize,
    allocation_requested_bytes: usize,
    reallocation_requests: usize,
    reallocation_requested_bytes: usize,
}

impl Counts {
    pub(super) fn observed(self) -> bool {
        self.allocation_requests > 0 && self.allocation_requested_bytes > 0
    }
}

fn record(pointer: *mut u8, bytes: usize, resize: bool) {
    let capture = ACTIVE.load(Ordering::Acquire);
    if capture == 0 || pointer.is_null() {
        return;
    }
    if let Ok(mut slot) = COUNTS.lock() {
        if let Some((_, counts)) = slot.as_mut().filter(|(id, _)| *id == capture) {
            if resize {
                counts.reallocation_requests = counts.reallocation_requests.saturating_add(1);
                counts.reallocation_requested_bytes =
                    counts.reallocation_requested_bytes.saturating_add(bytes);
            } else {
                counts.allocation_requests = counts.allocation_requests.saturating_add(1);
                counts.allocation_requested_bytes =
                    counts.allocation_requested_bytes.saturating_add(bytes);
            }
        }
    }
}

// SAFETY: All layouts and pointers go unchanged to System. Observation on the
// Linux benchmark runner uses only atomics and a static futex-backed mutex.
// Counting never allocates, unwinds, or touches the returned memory.
unsafe impl GlobalAlloc for DiagnosticAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies the GlobalAlloc layout.
        let pointer = unsafe { System.alloc(layout) };
        record(pointer, layout.size(), false);
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies the GlobalAlloc layout.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        record(pointer, layout.size(), false);
        pointer
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: The pointer and layouts are the caller's GlobalAlloc input.
        let pointer = unsafe { System.realloc(pointer, layout, size) };
        record(pointer, size, true);
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: System allocated this pointer using the supplied layout.
        unsafe { System.dealloc(pointer, layout) };
    }
}

struct Capture;

impl Drop for Capture {
    fn drop(&mut self) {
        ACTIVE.store(0, Ordering::Release);
        if let Ok(mut slot) = COUNTS.lock() {
            slot.take();
        }
    }
}

pub(super) fn measure(request: impl FnOnce()) -> Counts {
    let id = NEXT_CAPTURE.fetch_add(1, Ordering::Relaxed);
    assert_ne!(id, 0);
    {
        let mut slot = COUNTS.lock().expect("allocation counts");
        assert!(slot.is_none(), "allocation capture already active");
        *slot = Some((id, Counts::default()));
    }
    let capture = Capture;
    ACTIVE.store(id, Ordering::Release);
    request();
    ACTIVE.store(0, Ordering::Release);
    let (_, counts) = COUNTS
        .lock()
        .expect("allocation counts")
        .take()
        .expect("active capture");
    drop(capture);
    counts
}
