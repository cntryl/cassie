#![allow(unused_imports, dead_code)]
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, OpenAiRuntimeConfig};
use cassie::embeddings::{
    openai::OpenAiConfig, DistanceMetric, VectorIndexMetadata, VectorIndexRecord, VectorIndexType,
    DEFAULT_EMBEDDING_MODEL,
};
use cassie::types::{DataType, FieldSchema, Schema, Value, Vector};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

use super::support_sql as support;
use support::*;

#[path = "parameters.rs"]
mod parameters_cases;

#[path = "errors.rs"]
mod errors_cases;

#[path = "nulls.rs"]
mod nulls_cases;

#[path = "semantics.rs"]
mod semantics_cases;
