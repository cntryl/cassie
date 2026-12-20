//! Local provider kernels, provider batches and embedded source-derived vector writes.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($workload:literal, $scale:literal) => {
        scenario!(
            concat!("perf.embedding.", $workload, ".", $scale),
            "vector",
            "local_embedding",
            "tier1_hotpath_local_embedding",
            $workload,
            $scale,
            0,
            Tier1,
            Micro,
            Kernel,
            "document",
            Disabled,
            None,
            None
        )
    };
}

macro_rules! subsystem {
    ($access:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal) => {
        scenario!(
            concat!("perf.embedding.", $workload, ".", $scale),
            "vector",
            $access,
            "tier2_subsystem_local_embeddings",
            $workload,
            $scale,
            $rows,
            Tier2,
            Counted,
            Subsystem,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

macro_rules! embedded {
    ($workload:literal, $scale:literal) => {
        scenario!(
            concat!("perf.embedding.", $workload, ".", $scale),
            "vector",
            "local_embedding",
            "tier3_system_query",
            $workload,
            $scale,
            100_000,
            Tier3,
            Batch,
            Representative,
            "statement",
            Disabled,
            None,
            None
        )
    };
}

pub const KERNELS: &[PerformanceBenchmarkScenario] = &[
    kernel!("local_query_embedding_empty", "1-empty"),
    kernel!("local_query_embedding_single_digest", "8-short"),
    kernel!("local_query_embedding_partial_digest", "17-unicode"),
    kernel!("local_query_embedding_boundary", "384-unicode"),
    kernel!("local_query_embedding_medium", "768-medium"),
    kernel!("local_query_embedding_long", "1536-long"),
    kernel!("local_document_embedding_single", "384-medium"),
    kernel!("local_query_embedding_controlled", "768-controlled"),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!(
        "local_embedding",
        "local_document_embedding_batch",
        "8x17-mixed",
        8,
        "document"
    ),
    subsystem!(
        "local_embedding",
        "local_document_embedding_batch",
        "64x768-long",
        64,
        "document"
    ),
    subsystem!(
        "local_embedding",
        "local_document_embedding_batch",
        "16x384-controlled",
        16,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x1536-openai",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x96-compatible",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x96-tei",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x96-ollama-controlled",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x96-voyage",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "9x96-cohere",
        9,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_document_batch",
        "32x3072-compatible",
        32,
        "document"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_query",
        "1x96-voyage",
        1,
        "request"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_query",
        "1x96-cohere",
        1,
        "request"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_response_rejection",
        "1x96-compatible-declared-limit",
        1,
        "request"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_response_rejection",
        "1x96-compatible-chunked-limit",
        1,
        "request"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_response_rejection",
        "1x96-compatible-error-excerpt",
        1,
        "request"
    ),
    subsystem!(
        "remote_embedding",
        "remote_embedding_response_rejection",
        "4x96-compatible-duplicate-index",
        4,
        "request"
    ),
];

pub const EMBEDDED: &[PerformanceBenchmarkScenario] = &[
    embedded!("embedding_source_update_short", "100k-embedding-short"),
    embedded!("embedding_source_update_long", "100k-embedding-long"),
];
