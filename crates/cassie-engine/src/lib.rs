pub mod app;
#[doc(hidden)]
pub mod benchmark;

#[cfg(test)]
#[path = "benchmark_tests.rs"]
mod benchmark_tests;
pub mod catalog;
pub mod config;
pub mod embeddings;
pub mod executor;
pub mod hybrid;
pub mod midge;
pub mod planner;
pub mod runtime;
pub mod search;
pub mod sql;
pub mod types;
pub mod vector;

pub use app::{
    Cassie, CassieRuntimeConfigState, CassieSession, DatabaseBackupStream, DatabaseRestoreSession,
};
pub use cassie_runtime::CassieError;
pub use config::CassieRuntimeConfig;
