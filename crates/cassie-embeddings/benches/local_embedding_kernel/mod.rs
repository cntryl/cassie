use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_core::request::RequestCancellation;
use cassie_embeddings::local::{LocalProvider, LocalProviderConfig};
use cassie_embeddings::{Embedding, EmbeddingError, EmbeddingProvider, Interruption};

mod reference;

const OWNER: &str = "tier1_hotpath_local_embedding";
const MODEL: &str = "cassie-benchmark-local-v1";
const VARIANTS: usize = 8;
const ROUNDS: u64 = 16;

#[derive(Clone, Copy)]
enum Mode {
    Query,
    Document,
    Controlled,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Document => "document",
            Self::Controlled => "controlled_query",
        }
    }

    fn domain(self) -> &'static str {
        match self {
            Self::Query | Self::Controlled => "query",
            Self::Document => "document",
        }
    }

    fn embed(
        self,
        variant: &Variant,
        cancellation: &RequestCancellation,
    ) -> Result<Embedding, EmbeddingError> {
        match self {
            Self::Query => variant.provider.embed_query(&variant.input),
            Self::Document => {
                let values = variant
                    .provider
                    .embed_documents(std::slice::from_ref(&variant.input))?;
                let [embedding]: [Embedding; 1] =
                    values.try_into().expect("one document embedding");
                Ok(embedding)
            }
            Self::Controlled => variant.provider.embed_query_with_interruption(
                &variant.input,
                Interruption::new(None, cancellation),
            ),
        }
    }
}

struct Kernel {
    workload: &'static str,
    scale: &'static str,
    dimensions: usize,
    input_bytes: [usize; VARIANTS],
    unicode: bool,
    mode: Mode,
}

const KERNELS: [Kernel; 8] = [
    Kernel {
        workload: "local_query_embedding_empty",
        scale: "1-empty",
        dimensions: 1,
        input_bytes: [0; VARIANTS],
        unicode: false,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_query_embedding_single_digest",
        scale: "8-short",
        dimensions: 8,
        input_bytes: [12; VARIANTS],
        unicode: false,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_query_embedding_partial_digest",
        scale: "17-unicode",
        dimensions: 17,
        input_bytes: [96; VARIANTS],
        unicode: true,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_query_embedding_boundary",
        scale: "384-unicode",
        dimensions: 384,
        // The model, domain, separators and counter add 40 bytes to a query.
        input_bytes: [15, 16, 17, 23, 24, 25, 63, 64],
        unicode: true,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_query_embedding_medium",
        scale: "768-medium",
        dimensions: 768,
        input_bytes: [512; VARIANTS],
        unicode: false,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_query_embedding_long",
        scale: "1536-long",
        dimensions: 1_536,
        input_bytes: [4_096; VARIANTS],
        unicode: true,
        mode: Mode::Query,
    },
    Kernel {
        workload: "local_document_embedding_single",
        scale: "384-medium",
        dimensions: 384,
        input_bytes: [512; VARIANTS],
        unicode: true,
        mode: Mode::Document,
    },
    Kernel {
        workload: "local_query_embedding_controlled",
        scale: "768-controlled",
        dimensions: 768,
        input_bytes: [512; VARIANTS],
        unicode: false,
        mode: Mode::Controlled,
    },
];

struct Variant {
    provider: LocalProvider,
    input: String,
}

impl Kernel {
    fn case(&self) -> StressCase {
        StressCase::new(self.workload, self.scale)
            .parameter("dimensions", self.dimensions.to_string())
            .parameter("provider_mode", self.mode.label())
            .parameter("input_variants", VARIANTS.to_string())
            .parameter(
                "min_input_bytes",
                self.input_bytes.iter().min().unwrap().to_string(),
            )
            .parameter(
                "max_input_bytes",
                self.input_bytes.iter().max().unwrap().to_string(),
            )
            .runtime_contract(
                FixtureDeclaration::new(FixtureClass::Kernel, 0, format!("{OWNER}/{}", self.scale)),
                OperationUnit::Document,
            )
    }

    fn variant(&self, index: usize) -> Variant {
        let size = self.input_bytes[index];
        let (model, input) = if size == 0 {
            (format!("{MODEL}-{index}"), String::new())
        } else {
            (MODEL.to_owned(), text(size, self.unicode, index))
        };
        let provider = LocalProvider::with_config(LocalProviderConfig {
            model,
            dimensions: self.dimensions,
        })
        .expect("configure local embedding kernel provider");
        Variant { provider, input }
    }
}

fn text(size: usize, unicode: bool, index: usize) -> String {
    let fragment = if unicode {
        "café naïve "
    } else {
        "local model "
    };
    let body_bytes = size - 1;
    let mut input = fragment.repeat(body_bytes / fragment.len());
    input.push_str(&"x".repeat(body_bytes % fragment.len()));
    input.push(char::from(
        b'0' + u8::try_from(index).expect("variant index fits u8"),
    ));
    input
}

pub fn run(runner: &mut CassieStressRunner) {
    for kernel in &KERNELS {
        let case = kernel.case();
        if !runner.is_enabled(&case) {
            continue;
        }

        let started = Instant::now();
        let variants: [Variant; VARIANTS] = std::array::from_fn(|index| kernel.variant(index));
        let cancellation = RequestCancellation::new();
        should_match_reference_coordinate_bits(kernel, &variants, &cancellation);
        if matches!(kernel.mode, Mode::Controlled) {
            should_reject_precanceled_local_query(&variants[0]);
        }

        let operations = ROUNDS * u64::try_from(VARIANTS).expect("variant count fits u64");
        runner.measure_micro_batch(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            )
            .metadata("validated_micro", "true")
            .metadata("micro_validation", "varied_inputs_accumulated_output"),
            operations,
            || {
                let mut observed = 0_u64;
                for _ in 0..ROUNDS {
                    for variant in &variants {
                        let embedding = kernel
                            .mode
                            .embed(black_box(variant), &cancellation)
                            .expect("derive local kernel embedding");
                        let values = &embedding.values;
                        assert_eq!(values.len(), kernel.dimensions);
                        observed = observed
                            .wrapping_add(u64::from(values[0].to_bits()))
                            .wrapping_add(u64::from(values[values.len() - 1].to_bits()));
                        black_box(embedding);
                    }
                }
                black_box(observed);
                operations
            },
        );
    }
}

fn should_match_reference_coordinate_bits(
    kernel: &Kernel,
    variants: &[Variant],
    cancellation: &RequestCancellation,
) {
    for (variant, bytes) in variants.iter().zip(kernel.input_bytes) {
        // Arrange
        assert_eq!(variant.input.len(), bytes);
        let expected = reference::coordinates(
            variant.provider.model_name(),
            kernel.mode.domain(),
            &variant.input,
            kernel.dimensions,
        );

        // Act
        let actual = kernel
            .mode
            .embed(variant, cancellation)
            .expect("local embedding");

        // Assert
        assert_eq!(actual.values.len(), kernel.dimensions);
        assert!(actual
            .values
            .iter()
            .zip(&expected)
            .all(|(left, right)| left.to_bits() == right.to_bits()));
    }
}

fn should_reject_precanceled_local_query(variant: &Variant) {
    // Arrange
    let cancellation = RequestCancellation::new();
    cancellation.cancel();

    // Act
    let outcome = Mode::Controlled.embed(variant, &cancellation);

    // Assert
    assert!(matches!(outcome, Err(EmbeddingError::Canceled { provider }) if provider == "local"));
}
