use std::time::Instant;

use super::{column_type, declared};
use crate::app::Cassie;
use crate::catalog::Catalog;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::types::DataType;
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};
use cassie_runtime::{CassieError, ColumnMeta, QueryResult};

#[test]
fn should_reject_unresolved_non_null_catalog_type_with_42704() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
        .expect("memory Cassie fixture");
    let limits = CassieRuntimeLimits::default();
    let settings = ExecutionSettings::from(&limits);
    let controls = QueryExecutionControls::from_limits(settings, Instant::now());
    let mut column = ColumnMeta::text("value");
    column.data_type = "missing_catalog_type".into();
    // This in-range OID reaches the catalog lookup and has no registered type.
    column.type_oid = 1_000_000_000;
    let mut builder = QueryResult::try_builder(&controls).expect("result builder");
    builder.try_push_column(&column).expect("result column");
    let returned = builder.finish().expect("returned result");

    // Act
    let error = declared(&cassie, None, &returned).expect_err("unresolved type must fail");

    // Assert
    let error = CassieError::from(error);
    assert_eq!(error.sql_state(), "42704");
    assert_eq!(
        error.to_string(),
        "type \"missing_catalog_type\" does not exist"
    );
}

#[test]
fn should_keep_genuinely_untyped_constant_output_as_text() {
    // Arrange
    let catalog = Catalog::new();
    let column = ColumnMeta::from_data_type("constant", &DataType::Null);

    // Act
    let resolved = column_type(&column, &catalog, "postgres");

    // Assert
    assert_eq!(resolved, Some(DataType::Text));
}
