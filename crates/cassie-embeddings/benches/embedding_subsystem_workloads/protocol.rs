use std::time::Duration;

use cassie_embeddings::cohere::{CohereProvider, CohereProviderConfig};
use cassie_embeddings::compatible::{OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig};
use cassie_embeddings::ollama::{OllamaProvider, OllamaProviderConfig};
use cassie_embeddings::openai::{OpenAiProvider, OpenAiProviderConfig};
use cassie_embeddings::tei::{TeiProvider, TeiProviderConfig};
use cassie_embeddings::voyage::{VoyageProvider, VoyageProviderConfig};
use cassie_embeddings::EmbeddingProvider;
use serde_json::{json, Value};

use super::mock::CapturedRequest;

const API_KEY: &str = "bench-local-fixture-key";
const MODEL: &str = "bench-embedding-model";
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy)]
pub(super) enum Kind {
    OpenAi,
    Compatible,
    Tei,
    Ollama,
    Voyage,
    Cohere,
}

impl Kind {
    pub(super) fn provider(
        self,
        base_url: String,
        dimensions: usize,
        max_batch_size: usize,
        response_limit: usize,
    ) -> Box<dyn EmbeddingProvider> {
        let model = self.model().to_owned();
        let timeout = TIMEOUT;
        let max_retries = 0;
        match self {
            Self::OpenAi => Box::new(
                OpenAiProvider::with_config(OpenAiProviderConfig {
                    api_key: API_KEY.to_owned(),
                    model,
                    timeout,
                    max_batch_size,
                    max_retries,
                    base_url,
                })
                .expect("OpenAI fixture config")
                .with_max_response_bytes(response_limit),
            ),
            Self::Compatible => Box::new(
                OpenAiCompatibleProvider::with_config(OpenAiCompatibleProviderConfig {
                    base_url,
                    api_key: Some(API_KEY.to_owned()),
                    model,
                    dimensions,
                    timeout,
                    max_batch_size,
                    max_retries,
                })
                .expect("OpenAI-compatible fixture config")
                .with_max_response_bytes(response_limit),
            ),
            Self::Tei => Box::new(
                TeiProvider::with_config(TeiProviderConfig {
                    base_url,
                    model,
                    dimensions,
                    timeout,
                    max_batch_size,
                    max_retries,
                })
                .expect("TEI fixture config")
                .with_max_response_bytes(response_limit),
            ),
            Self::Ollama => Box::new(
                OllamaProvider::with_config(OllamaProviderConfig {
                    base_url,
                    model,
                    dimensions,
                    timeout,
                    max_batch_size,
                    max_retries,
                })
                .expect("Ollama fixture config")
                .with_max_response_bytes(response_limit),
            ),
            Self::Voyage => Box::new(
                VoyageProvider::with_config(VoyageProviderConfig {
                    api_key: API_KEY.to_owned(),
                    base_url,
                    model,
                    dimensions,
                    timeout,
                    max_batch_size,
                    max_retries,
                })
                .expect("Voyage fixture config")
                .with_max_response_bytes(response_limit),
            ),
            Self::Cohere => Box::new(
                CohereProvider::with_config(CohereProviderConfig {
                    api_key: API_KEY.to_owned(),
                    base_url,
                    model,
                    dimensions,
                    timeout,
                    max_batch_size,
                    max_retries,
                })
                .expect("Cohere fixture config")
                .with_max_response_bytes(response_limit),
            ),
        }
    }

    fn model(self) -> &'static str {
        match self {
            Self::OpenAi => "text-embedding-3-small",
            _ => MODEL,
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi | Self::Compatible | Self::Voyage => "/v1/embeddings",
            Self::Tei => "/embed",
            Self::Ollama => "/api/embed",
            Self::Cohere => "/v2/embed",
        }
    }

    pub(super) fn response(self, vectors: &[Vec<f32>], duplicate_index: bool) -> Value {
        match self {
            Self::OpenAi | Self::Compatible | Self::Voyage => {
                let data = vectors
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, embedding)| {
                        let index = if duplicate_index && index == 3 {
                            1
                        } else {
                            index
                        };
                        json!({"index": index, "embedding": embedding})
                    })
                    .collect::<Vec<_>>();
                if matches!(self, Self::OpenAi) {
                    json!({"data": data, "usage": {"prompt_tokens": 32, "total_tokens": 32}})
                } else {
                    json!({"data": data})
                }
            }
            Self::Tei => json!(vectors),
            Self::Ollama => json!({"embeddings": vectors}),
            Self::Cohere => json!({"embeddings": {"float": vectors}}),
        }
    }

    pub(super) fn should_send_expected_request(
        self,
        request: &CapturedRequest,
        inputs: &[String],
        dimensions: usize,
        query: bool,
    ) {
        // Arrange
        let expected_line = format!("POST {} HTTP/1.1", self.endpoint());
        let expected_auth = match self {
            Self::Tei | Self::Ollama => None,
            _ => Some(format!("Bearer {API_KEY}")),
        };
        let model = self.model();
        let expected_body = match self {
            Self::OpenAi | Self::Compatible | Self::Ollama => {
                json!({"model": model, "input": inputs})
            }
            Self::Tei => json!({"inputs": inputs}),
            Self::Voyage => json!({
                "model": model,
                "input": inputs,
                "input_type": if query { "query" } else { "document" },
                "output_dimension": dimensions,
                "output_dtype": "float",
                "truncation": true
            }),
            Self::Cohere => json!({
                "model": model,
                "texts": inputs,
                "input_type": if query { "search_query" } else { "search_document" },
                "embedding_types": ["float"],
                "output_dimension": dimensions
            }),
        };

        // Act
        let actual_body: Value =
            serde_json::from_slice(&request.body).expect("provider request JSON");

        // Assert
        assert_eq!(request.line, expected_line);
        assert_eq!(request.authorization, expected_auth);
        assert_eq!(actual_body, expected_body);
    }
}
