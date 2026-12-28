//! Only the published Midge cloud HTTP attempt metadata is admissible evidence.

use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};

#[derive(Debug, Default, serde::Serialize)]
pub(super) struct Attempt {
    method: String,
    status: u64,
    request_body_bytes: u64,
    response_body_bytes: u64,
    transport_error: bool,
    cancelled: bool,
}

#[cfg(feature = "sqrzl-scratch-probe")]
impl Attempt {
    pub(super) fn is_successful_write(&self) -> bool {
        self.method == "PUT"
            && (200..300).contains(&self.status)
            && !self.transport_error
            && !self.cancelled
    }

    pub(super) fn is_successful_read(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD")
            && (200..300).contains(&self.status)
            && !self.transport_error
            && !self.cancelled
    }
}

impl Visit for Attempt {
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "method" {
            value.clone_into(&mut self.method);
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "status" => self.status = value,
            "request_body_bytes" => self.request_body_bytes = value,
            "response_body_bytes" => self.response_body_bytes = value,
            _ => {}
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        match field.name() {
            "transport_error" => self.transport_error = value,
            "cancelled" => self.cancelled = value,
            _ => {}
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Capture(Arc<Mutex<Vec<Attempt>>>);

impl Capture {
    pub(super) fn take(&self) -> Vec<Attempt> {
        std::mem::take(&mut *self.0.lock().expect("provider observations"))
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "midge::cloud_io" && metadata.is_event()
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if self.enabled(event.metadata()) {
            let mut attempt = Attempt::default();
            event.record(&mut attempt);
            self.0.lock().expect("provider observations").push(attempt);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[cfg(test)]
mod tests {
    use super::Capture;

    /// Refs #1674.
    #[test]
    fn should_isolate_transport_metadata_given_private_fields_when_draining_capture() {
        // Arrange
        // Keep an independent dispatcher alive for callsite registration while
        // other test threads may first encounter these sites untraced.
        let _anchor = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let capture = Capture::default();

        // Act
        let (before, during) = tracing::subscriber::with_default(capture.clone(), || {
            tracing::debug!(target: "midge::unrelated", method = "PUT", status = 200_u16);
            tracing::debug!(
                target: "midge::cloud_io",
                method = "GET",
                status = 206_u16,
                request_body_bytes = 0_usize,
                response_body_bytes = 32_u64,
                transport_error = false,
                cancelled = false,
                url = "private-path",
                "unrelated message"
            );
            let before = capture.take();
            let during = capture.take();
            (before, during)
        });

        // Assert
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].method, "GET");
        assert_eq!(before[0].status, 206);
        assert_eq!(before[0].request_body_bytes, 0);
        assert_eq!(before[0].response_body_bytes, 32);
        assert!(!before[0].transport_error);
        assert!(!before[0].cancelled);
        assert!(!serde_json::to_string(&before)
            .unwrap()
            .contains("private-path"));
        assert!(during.is_empty());
    }
}
