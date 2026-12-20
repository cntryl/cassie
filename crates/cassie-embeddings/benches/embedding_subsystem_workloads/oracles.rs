use std::time::Instant;

use cassie_core::request::RequestCancellation;
use cassie_embeddings::provider::active_controlled_request_workers_for_diagnostics;
use cassie_embeddings::{Embedding, EmbeddingError, EmbeddingProvider, Interruption};

pub(super) fn should_preserve_vector_bits(actual: &[Embedding], expected: &[Vec<f32>]) {
    assert_eq!(actual.len(), expected.len());
    for (embedding, expected) in actual.iter().zip(expected) {
        assert_eq!(embedding.values.len(), expected.len());
        for (actual, expected) in embedding.values.iter().zip(expected) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }
}

pub(super) fn should_skip_requests_before_admission(provider: &dyn EmbeddingProvider) {
    // Arrange
    let cancellation = RequestCancellation::new();
    let expired = Interruption::new(Some(Instant::now()), &cancellation);

    // Act
    let empty = provider.embed_documents(&[]).expect("empty remote batch");
    let timed_out = provider.embed_documents_with_interruption(&[], expired);
    cancellation.cancel();
    let canceled = provider.embed_query_with_interruption(
        "canceled before requesting an embedding",
        Interruption::new(None, &cancellation),
    );

    // Assert
    assert!(empty.is_empty());
    let provider_name = provider.provider_name();
    assert!(matches!(
        timed_out,
        Err(EmbeddingError::Timeout { provider, message })
            if provider == provider_name && message == "query deadline exceeded"
    ));
    assert!(matches!(
        canceled,
        Err(EmbeddingError::Canceled { provider }) if provider == provider_name
    ));
    assert_eq!(active_controlled_request_workers_for_diagnostics(), 0);
}
