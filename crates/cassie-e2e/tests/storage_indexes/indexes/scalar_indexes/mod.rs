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

#[path = "semantics.rs"]
mod semantics_cases;
use semantics_cases::*;

#[path = "covered_json.rs"]
mod covered_json_cases;

#[path = "restart.rs"]
mod restart_cases;

#[path = "resources.rs"]
mod resources_cases;

fn create_indexed_and_plain_tables(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    tables: [&str; 2],
    definition: &str,
    index_columns: &str,
    rows: &[Value],
) {
    let [indexed, plain] = tables;
    for table in tables {
        cassie
            .execute_sql(
                session,
                &format!("CREATE TABLE {table} ({definition})"),
                vec![],
            )
            .expect("create table");
    }
    cassie
        .execute_sql(
            session,
            &format!("CREATE INDEX {indexed}_idx ON {indexed} USING btree ({index_columns})"),
            vec![],
        )
        .expect("create scalar index");
    for table in [indexed, plain] {
        for value in rows {
            cassie
                .execute_sql(
                    session,
                    &format!("INSERT INTO {table} (x) VALUES ($1)"),
                    vec![value.clone()],
                )
                .expect("insert row");
        }
    }
}

#[path = "parameters.rs"]
mod parameters_cases;

#[path = "nulls.rs"]
mod nulls_cases;

#[path = "suffix_range.rs"]
mod suffix_range;
use suffix_range::*;
