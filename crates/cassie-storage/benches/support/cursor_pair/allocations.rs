//! Allocation requests on the synchronous cursor caller thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

#[global_allocator]
static ALLOCATOR: CursorAllocator = CursorAllocator;

struct CursorAllocator;

static CAPTURING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static COUNTS: Cell<Option<Counts>> = const { Cell::new(None) };
}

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
    if CAPTURING.load(Ordering::Relaxed) && !pointer.is_null() {
        let _ = COUNTS.try_with(|slot| {
            if let Some(mut counts) = slot.get() {
                if resize {
                    counts.reallocation_requests = counts.reallocation_requests.saturating_add(1);
                    counts.reallocation_requested_bytes =
                        counts.reallocation_requested_bytes.saturating_add(bytes);
                } else {
                    counts.allocation_requests = counts.allocation_requests.saturating_add(1);
                    counts.allocation_requested_bytes =
                        counts.allocation_requested_bytes.saturating_add(bytes);
                }
                slot.set(Some(counts));
            }
        });
    }
}

// SAFETY: System receives the original layout, pointer and size for each call.
// Recording uses only a relaxed atomic and const, destructor-free thread-local
// integers. The recorder does not allocate, panic or access the pointed-to bytes.
unsafe impl GlobalAlloc for CursorAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies the layout required by GlobalAlloc.
        let pointer = unsafe { System.alloc(layout) };
        record(pointer, layout.size(), false);
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies the layout required by GlobalAlloc.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        record(pointer, layout.size(), false);
        pointer
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: System allocated this pointer, and the caller supplies its layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: System allocated this pointer, and the caller supplies its layout and new size.
        let pointer = unsafe { System.realloc(ptr, layout, new_size) };
        record(pointer, new_size, true);
        pointer
    }
}

struct Capture;

impl Drop for Capture {
    fn drop(&mut self) {
        COUNTS.set(None);
        CAPTURING.store(false, Ordering::Release);
    }
}

pub(super) fn measure<T>(scan: impl FnOnce() -> T) -> (T, Counts) {
    assert!(
        !CAPTURING.swap(true, Ordering::AcqRel),
        "allocation capture already enabled"
    );
    let capture = Capture;
    COUNTS.set(Some(Counts::default()));
    let result = scan();
    let counts = COUNTS.take().expect("allocation capture remains active");
    drop(capture);
    (result, counts)
}
