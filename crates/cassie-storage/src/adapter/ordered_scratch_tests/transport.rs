//! Only the published Midge cloud HTTP attempt metadata is admissible evidence.

#[cfg(test)]
mod tests {
    use super::Capture;

    /// Refs #1674.
    #[test]
    fn should_capture_only_transport_metadata_and_separate_observation_windows() {
        // Arrange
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
