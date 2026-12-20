use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{self, CountedObservation, OperationUnit};
use cassie_core::request::RequestCancellation;
use cassie_embeddings::provider::active_controlled_request_workers_for_diagnostics;
use cassie_embeddings::{
    Embedding, EmbeddingError, EmbeddingProvider, Interruption, DEFAULT_MAX_RESPONSE_BYTES,
};

use super::{oracles, subsystem_case};

#[path = "mock.rs"]
mod mock;
#[path = "protocol.rs"]
mod protocol;

use mock::{Framing, Reply, Server};
use protocol::Kind;

const STANDARD_BATCH: usize = 4;
const STANDARD_INVOCATIONS: usize = 8;
const RESPONSE_LIMIT: usize = 256;
const REJECTED_BYTES: [u8; RESPONSE_LIMIT + 1] = [b'x'; RESPONSE_LIMIT + 1];

#[derive(Clone, Copy)]
enum Operation {
    Documents,
    ControlledDocuments,
    ControlledQuery,
}

impl Operation {
    fn is_query(self) -> bool {
        matches!(self, Self::ControlledQuery)
    }

    fn call(
        self,
        provider: &dyn EmbeddingProvider,
        inputs: &[String],
        cancellation: &RequestCancellation,
    ) -> Result<Output, EmbeddingError> {
        let interruption = Interruption::new(None, cancellation);
        match self {
            Self::Documents => provider.embed_documents(inputs).map(Output::Documents),
            Self::ControlledDocuments => provider
                .embed_documents_with_interruption(inputs, interruption)
                .map(Output::Documents),
            Self::ControlledQuery => provider
                .embed_query_with_interruption(&inputs[0], interruption)
                .map(Output::Query),
        }
    }
}

enum Output {
    Documents(Vec<Embedding>),
    Query(Embedding),
}

impl Output {
    fn vectors(&self) -> &[Embedding] {
        match self {
            Self::Documents(batch) => batch,
            Self::Query(query) => std::slice::from_ref(query),
        }
    }
}

#[derive(Clone, Copy)]
enum Response {
    Success,
    ExactLimit,
    DeclaredLimit,
    ChunkedLimit,
    ErrorExcerpt,
    DuplicateIndex,
}

impl Response {
    fn success(self) -> bool {
        matches!(self, Self::Success | Self::ExactLimit)
    }

    fn expected_error(self) -> Option<EmbeddingError> {
        match self {
            Self::Success | Self::ExactLimit => None,
            Self::DeclaredLimit | Self::ChunkedLimit => Some(EmbeddingError::ResponseTooLarge {
                provider: "openai_compatible".to_owned(),
                limit_bytes: RESPONSE_LIMIT,
            }),
            Self::ErrorExcerpt => Some(EmbeddingError::RequestError(format!(
                "OpenAI-compatible request failed with status {}: fixture{}",
                reqwest::StatusCode::BAD_REQUEST,
                "x".repeat(1_015)
            ))),
            Self::DuplicateIndex => Some(EmbeddingError::ParseError(
                "OpenAI-compatible response index 1 does not match expected index 2".to_owned(),
            )),
        }
    }

    fn error_kind(self, error: &EmbeddingError) -> bool {
        matches!(
            (self, error),
            (
                Self::DeclaredLimit | Self::ChunkedLimit,
                EmbeddingError::ResponseTooLarge {
                    limit_bytes: RESPONSE_LIMIT,
                    ..
                }
            ) | (Self::ErrorExcerpt, EmbeddingError::RequestError(_))
                | (Self::DuplicateIndex, EmbeddingError::ParseError(_))
        )
    }
}

struct Case {
    kind: Kind,
    scale: &'static str,
    dimensions: usize,
    inputs: usize,
    batch_size: usize,
    invocations: usize,
    operation: Operation,
    response: Response,
}

impl Case {
    fn workload_and_unit(&self) -> (&'static str, OperationUnit) {
        if !self.response.success() {
            (
                "remote_embedding_response_rejection",
                OperationUnit::Request,
            )
        } else if self.operation.is_query() {
            ("remote_embedding_query", OperationUnit::Request)
        } else {
            ("remote_embedding_document_batch", OperationUnit::Document)
        }
    }

    fn vectors(&self) -> Vec<Vec<f32>> {
        (0..self.inputs)
            .map(|ordinal| {
                (0..self.dimensions)
                    .map(|component| {
                        let coordinate = (ordinal * 13 + component * 7) % 2_048;
                        let coordinate = u16::try_from(coordinate).expect("bounded fixture value");
                        f32::from(coordinate) / 1_024.0 - 1.0
                    })
                    .collect()
            })
            .collect()
    }

    fn replies(&self, vectors: &[Vec<f32>]) -> Replies {
        let mut replies = Vec::new();
        let mut body_bytes = 0;
        let mut response_limit = DEFAULT_MAX_RESPONSE_BYTES;
        for chunk in vectors.chunks(self.batch_size) {
            let (framing, status, body) = match self.response {
                Response::DeclaredLimit | Response::ChunkedLimit => {
                    response_limit = RESPONSE_LIMIT;
                    let framing = if matches!(self.response, Response::DeclaredLimit) {
                        Framing::DeclaredOnly
                    } else {
                        Framing::Chunked
                    };
                    (framing, "200 OK", REJECTED_BYTES.to_vec())
                }
                Response::ErrorExcerpt => {
                    let body = format!("fixture\n\0{}€ remaining excerpt", "x".repeat(1_015));
                    (Framing::ContentLength, "400 Bad Request", body.into_bytes())
                }
                Response::Success | Response::ExactLimit | Response::DuplicateIndex => {
                    let duplicate = matches!(self.response, Response::DuplicateIndex);
                    let body = serde_json::to_vec(&self.kind.response(chunk, duplicate))
                        .expect("prebuild provider response");
                    if matches!(self.response, Response::ExactLimit) {
                        response_limit = body.len();
                    }
                    (Framing::ContentLength, "200 OK", body)
                }
            };
            body_bytes += body.len();
            replies.push(Reply::new(status, framing, &body));
        }
        Replies {
            wire_responses: replies,
            body_bytes,
            bytes_sent: if matches!(self.response, Response::DeclaredLimit) {
                0
            } else {
                body_bytes
            },
            response_limit,
        }
    }
}

struct Replies {
    wire_responses: Vec<Reply>,
    body_bytes: usize,
    bytes_sent: usize,
    response_limit: usize,
}

pub(super) fn run(runner: &mut stress::CassieStressRunner) {
    for (kind, scale, dimensions, operation) in [
        (Kind::OpenAi, "9x1536-openai", 1_536, Operation::Documents),
        (
            Kind::Compatible,
            "9x96-compatible",
            96,
            Operation::Documents,
        ),
        (Kind::Tei, "9x96-tei", 96, Operation::Documents),
        (
            Kind::Ollama,
            "9x96-ollama-controlled",
            96,
            Operation::ControlledDocuments,
        ),
        (Kind::Voyage, "9x96-voyage", 96, Operation::Documents),
        (Kind::Cohere, "9x96-cohere", 96, Operation::Documents),
    ] {
        run_case(
            runner,
            &Case {
                kind,
                scale,
                dimensions,
                inputs: 9,
                batch_size: STANDARD_BATCH,
                invocations: STANDARD_INVOCATIONS,
                operation,
                response: Response::Success,
            },
        );
    }
    run_case(
        runner,
        &Case {
            kind: Kind::Compatible,
            scale: "32x3072-compatible",
            dimensions: 3_072,
            inputs: 32,
            batch_size: 32,
            invocations: 4,
            operation: Operation::Documents,
            response: Response::ExactLimit,
        },
    );
    for (kind, scale) in [(Kind::Voyage, "1x96-voyage"), (Kind::Cohere, "1x96-cohere")] {
        run_case(
            runner,
            &Case {
                kind,
                scale,
                dimensions: 96,
                inputs: 1,
                batch_size: 1,
                invocations: STANDARD_INVOCATIONS,
                operation: Operation::ControlledQuery,
                response: Response::Success,
            },
        );
    }
    for (scale, inputs, response) in [
        ("1x96-compatible-declared-limit", 1, Response::DeclaredLimit),
        ("1x96-compatible-chunked-limit", 1, Response::ChunkedLimit),
        ("1x96-compatible-error-excerpt", 1, Response::ErrorExcerpt),
        (
            "4x96-compatible-duplicate-index",
            4,
            Response::DuplicateIndex,
        ),
    ] {
        run_case(
            runner,
            &Case {
                kind: Kind::Compatible,
                scale,
                dimensions: 96,
                inputs,
                batch_size: inputs,
                invocations: STANDARD_INVOCATIONS,
                operation: Operation::Documents,
                response,
            },
        );
    }
}

fn run_case(runner: &mut stress::CassieStressRunner, config: &Case) {
    let (workload, unit) = config.workload_and_unit();
    let case = subsystem_case(workload, config.scale, config.inputs, unit);
    if !runner.is_enabled(&case) {
        return;
    }

    let setup = Instant::now();
    let inputs = (0..config.inputs)
        .map(|ordinal| {
            format!("Café projection event {ordinal:02} carries a distinct source description.")
        })
        .collect::<Vec<_>>();
    let vectors = config.vectors();
    let replies = config.replies(&vectors);
    let requests_per_invocation = replies.wire_responses.len();
    let requests_per_sample = config.invocations * requests_per_invocation;
    let server = Server::start(replies.wire_responses);
    let provider = config.kind.provider(
        server.base_url(),
        config.dimensions,
        config.batch_size,
        replies.response_limit,
    );
    let cancellation = RequestCancellation::new();
    let call = || {
        config
            .operation
            .call(provider.as_ref(), &inputs, &cancellation)
    };
    should_respect_provider_protocol(config, provider.as_ref(), &inputs, &vectors, &server, call);
    let operations = if unit == OperationUnit::Document {
        config.inputs
    } else {
        1
    };
    let cardinality = if config.response.success() {
        config.inputs
    } else {
        0
    };

    runner.measure_counted(
        case.parameter("provider", provider.provider_name())
            .parameter("dimensions", config.dimensions.to_string())
            .parameter("max_batch_size", config.batch_size.to_string())
            .parameter(
                "fixture_invocations_per_sample",
                config.invocations.to_string(),
            )
            .parameter("operations_per_invocation", operations.to_string())
            .parameter("result_cardinality_per_invocation", cardinality.to_string())
            .parameter(
                "http_requests_per_invocation",
                requests_per_invocation.to_string(),
            )
            .parameter("http_requests_per_sample", requests_per_sample.to_string())
            .parameter(
                "http_body_bytes_per_invocation",
                replies.body_bytes.to_string(),
            )
            .parameter(
                "http_body_bytes_sent_per_invocation",
                replies.bytes_sent.to_string(),
            )
            .parameter("max_response_bytes", replies.response_limit.to_string())
            .metadata(
                "setup_time_ns",
                setup.elapsed().as_nanos().max(1).to_string(),
            ),
        || {
            observe(
                &server,
                config,
                call,
                unit,
                cardinality,
                requests_per_sample,
            )
        },
    );
}

fn observe<'a>(
    server: &'a Server,
    config: &Case,
    call: impl Fn() -> Result<Output, EmbeddingError>,
    unit: OperationUnit,
    cardinality: usize,
    requests_per_sample: usize,
) -> Observation<'a> {
    let starting_requests = server.requests();
    let mut operations_completed = 0;
    let mut vectors_returned = 0;
    for _ in 0..config.invocations {
        match black_box(call()) {
            Ok(result) => {
                let count = result.vectors().len();
                assert_eq!(count, cardinality);
                assert!(cardinality > 0, "rejected case returned success");
                vectors_returned += count;
                operations_completed += if unit == OperationUnit::Document {
                    count
                } else {
                    1
                };
            }
            Err(error) => {
                assert!(
                    config.response.error_kind(&error),
                    "unexpected rejection: {error}"
                );
                operations_completed += 1;
            }
        }
    }
    Observation {
        server,
        starting_requests,
        requests_per_sample,
        operations_completed,
        vectors_returned,
    }
}

fn should_respect_provider_protocol(
    config: &Case,
    provider: &dyn EmbeddingProvider,
    inputs: &[String],
    expected: &[Vec<f32>],
    server: &Server,
    call: impl FnOnce() -> Result<Output, EmbeddingError>,
) {
    // Arrange
    oracles::should_skip_requests_before_admission(provider);
    assert_eq!(server.requests(), 0);
    assert_eq!(provider.dimensions(), config.dimensions);

    // Act
    let output = call();
    let requests = server.take_preflight_requests();

    // Assert
    if let Some(expected_error) = config.response.expected_error() {
        let Err(error) = output else {
            panic!("provider must report the expected rejection");
        };
        assert!(config.response.error_kind(&error));
        assert_eq!(error.to_string(), expected_error.to_string());
    } else {
        let output = output.expect("remote provider returns its vectors");
        oracles::should_preserve_vector_bits(output.vectors(), expected);
    }
    let request_count = inputs.len().div_ceil(config.batch_size);
    assert_eq!(server.requests(), request_count);
    assert_eq!(requests.len(), request_count);
    for (actual, expected_inputs) in requests.iter().zip(inputs.chunks(config.batch_size)) {
        config.kind.should_send_expected_request(
            actual,
            expected_inputs,
            config.dimensions,
            config.operation.is_query(),
        );
    }
    assert_eq!(active_controlled_request_workers_for_diagnostics(), 0);
}

struct Observation<'a> {
    server: &'a Server,
    starting_requests: usize,
    requests_per_sample: usize,
    operations_completed: usize,
    vectors_returned: usize,
}

impl CountedObservation for Observation<'_> {
    fn completed_operations(&self) -> u64 {
        u64::try_from(self.operations_completed).expect("completed count fits u64")
    }

    fn result_cardinality(&self) -> u64 {
        u64::try_from(self.vectors_returned).expect("returned count fits u64")
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn finish_sample(self) {
        assert_eq!(
            self.server.requests(),
            self.starting_requests + self.requests_per_sample
        );
        assert_eq!(active_controlled_request_workers_for_diagnostics(), 0);
    }
}
