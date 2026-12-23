//! Midge's spans: which they are, and ending them when their work ends.

use std::cell::RefCell;
use std::time::SystemTime;

use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::Context;
use tracing::{span, Metadata, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, Layer};
use tracing_subscriber::registry::LookupSpan;

/// Finished spans one thread may hold until its operation ends.
const MAX_PENDING: usize = 64;

thread_local! {
    static FINISHED: RefCell<Vec<(Context, SystemTime)>> = const { RefCell::new(Vec::new()) };
}

/// A Midge span or event. Midge names both `midge.*`.
pub(super) fn is_storage(metadata: &Metadata<'_>) -> bool {
    metadata.name().starts_with("midge.") && metadata.target().starts_with("cntryl_midge")
}

/// Midge keeps a commit's span referenced until the next write to its family,
/// which would hold the span back from export on an idle server. This ends each
/// storage span when the operation around it leaves its own span, which is
/// after Midge has recorded any failure on it.
///
/// It must run inside the exporting layer, while the storage span's context is
/// still attached.
pub(super) struct EndStorageSpans;

impl<S> Layer<S> for EndStorageSpans
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn on_exit(&self, id: &span::Id, context: LayerContext<'_, S>) {
        let Some(span) = context.span(id) else {
            return;
        };
        if is_storage(span.metadata()) {
            let current = Context::current();
            if current.span().is_recording() {
                FINISHED.with_borrow_mut(|finished| {
                    // A thread with no operation of its own never drains, so
                    // the oldest span, long since complete, makes room.
                    if finished.len() == MAX_PENDING {
                        let (oldest, at) = finished.remove(0);
                        oldest.span().end_with_timestamp(at);
                    }
                    finished.push((current, SystemTime::now()));
                });
            }
        } else {
            for (finished, at) in FINISHED.with_borrow_mut(std::mem::take) {
                finished.span().end_with_timestamp(at);
            }
        }
    }
}
