use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::catalog::property_graph::{
    GraphEdgeMeta, GraphEndpointMeta, GraphKeyColumn, GraphLabelMeta, GraphPropertyMeta,
    GraphVertexMeta, PropertyGraphMeta,
};
use cassie_core::types::DataType;
use cassie_ddl::lifecycle::property_graph_dependents::{
    reject_column_change, reject_key_nullable, reject_table_drop, reject_unbacked_keys,
    rewrite_tables,
};
use cassie_runtime::{CassieError, DiagnosticError};

use super::{case, measure_observed};

const TABLE: &str = "tenant.sales.orders";
const NEW_TABLE: &str = "tenant.archive.orders";
const EDGE_TABLE: &str = "tenant.sales.link";

fn key(name: &str) -> GraphKeyColumn {
    GraphKeyColumn {
        name: name.to_owned(),
        data_type: DataType::BigInt,
    }
}

fn label() -> GraphLabelMeta {
    GraphLabelMeta {
        name: "order".into(),
        properties: vec![GraphPropertyMeta {
            name: "payload".into(),
            column: "payload".into(),
            data_type: DataType::Text,
        }],
    }
}

fn endpoint(column: &str) -> GraphEndpointMeta {
    GraphEndpointMeta {
        columns: vec![column.to_owned()],
        vertex_alias: "vertex".into(),
    }
}

fn graph_fixture(len: usize, invalid: bool) -> Vec<PropertyGraphMeta> {
    (0..len)
        .map(|index| {
            let field = if invalid && index % 4 == 0 {
                "old_id"
            } else {
                "id"
            };
            PropertyGraphMeta {
                name: format!("tenant.sales.graph_{index:03}"),
                object_id: u64::try_from(index + 10).expect("bounded object id"),
                graph_id: format!("00000000-0000-0000-0001-{index:012x}"),
                database_id: "00000000-0000-0000-0002-000000000000".into(),
                vertices: vec![GraphVertexMeta {
                    mapping_id: format!("00000000-0000-0000-0003-{index:012x}"),
                    alias: "vertex".into(),
                    table: TABLE.into(),
                    key: vec![key(field)],
                    labels: vec![label()],
                }],
                edges: vec![GraphEdgeMeta {
                    mapping_id: format!("00000000-0000-0000-0004-{index:012x}"),
                    alias: "edge".into(),
                    table: EDGE_TABLE.into(),
                    key: vec![key("link_id")],
                    source: endpoint("source_id"),
                    destination: endpoint("destination_id"),
                    labels: Vec::new(),
                }],
            }
        })
        .collect()
}

fn graph_changes(graphs: &[PropertyGraphMeta]) -> Result<Vec<PropertyGraphMeta>, CassieError> {
    reject_unbacked_keys(
        TABLE,
        black_box(graphs),
        |columns| matches!(columns, [column] if column.name == "id" && column.data_type == DataType::BigInt),
    )?;
    let mut rewritten = graphs.to_vec();
    for graph in &mut rewritten {
        rewrite_tables(graph, |table| {
            (table == TABLE).then(|| NEW_TABLE.to_owned())
        });
    }
    Ok(rewritten)
}

fn should_preserve_mapping_identity_and_block_unbacked_keys(
    graphs: &[PropertyGraphMeta],
    invalid: bool,
) -> usize {
    // Arrange
    let dependents = (0..graphs.len())
        .step_by(4)
        .map(|index| format!("property graph graph_{index:03}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut expected = graphs.to_vec();
    for graph in &mut expected {
        graph.vertices[0].table = NEW_TABLE.into();
    }

    // Act
    let result = graph_changes(graphs);
    let table_block = reject_table_drop(TABLE, graphs, true);
    let column_block = reject_column_change(TABLE, "payload", graphs, false);
    let nullable_block = reject_key_nullable(TABLE, "id", graphs);

    // Assert
    assert_eq!(table_block.expect_err("mapped table").sql_state(), "0A000");
    assert_eq!(
        column_block.expect_err("mapped property").sql_state(),
        "2BP01"
    );
    assert_eq!(
        nullable_block.expect_err("mapped identity").sql_state(),
        "2BP01"
    );
    if invalid {
        let error = result.expect_err("unbacked key must stop the workflow");
        let CassieError::Diagnostic(diagnostic) = error else {
            panic!("expected graph dependency diagnostic");
        };
        assert_eq!(
            *diagnostic,
            DiagnosticError::new(
                "2BP01",
                "cannot change the key of table orders because property graphs depend on it",
            )
            .with_detail(format!("dependent objects: {dependents}"))
        );
        0
    } else {
        assert_eq!(result.expect("backed graph keys"), expected);
        expected.len()
    }
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for (scale, graphs, invalid) in [
        ("8-graphs-backed", 8, false),
        ("32-graphs-unbacked", 32, true),
    ] {
        let case = case(
            "ddl_graph_guard_batch",
            scale,
            graphs,
            OperationUnit::Workflow,
        )
        .parameter(
            "unbacked_keys",
            if invalid { graphs / 4 } else { 0 }.to_string(),
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = graph_fixture(graphs, invalid);
        let cardinality =
            should_preserve_mapping_identity_and_block_unbacked_keys(&fixture, invalid);
        measure_observed(runner, case, started, 16, cardinality, || {
            black_box(graph_changes(&fixture)).map_or(0, |rewritten| rewritten.len())
        });
    }
}
