use std::time::Instant;

use serde_json::json;

use super::super::fulltext_read::SearchProjectionColumn;
use super::super::BinaryOp;
use super::*;
use crate::config::CassieRuntimeLimits;
use cassie_catalog::FieldMeta;
use cassie_search::query::{SearchQueryInput, SearchSyntax};

fn controls() -> QueryExecutionControls {
    let limits = CassieRuntimeLimits {
        query_timeout_ms: 0,
        ..CassieRuntimeLimits::default()
    };
    QueryExecutionControls::from_limits(&limits, Instant::now())
}

fn schema() -> CollectionSchema {
    CollectionSchema {
        collection: "docs".to_owned(),
        fields: [
            ("body", DataType::Text),
            ("made", DataType::Date),
            ("size", DataType::BigInt),
        ]
        .into_iter()
        .map(|(name, data_type)| FieldMeta::declared(name.to_owned(), data_type, false, None))
        .collect(),
    }
}

fn spec() -> FulltextFilteredReadSpec {
    let query = SearchQueryInput::new("alpha", SearchSyntax::Terms);
    let column = |name: &str, output_name: &str| SearchProjectionColumn {
        name: name.to_owned(),
        output_name: output_name.to_owned(),
    };
    FulltextFilteredReadSpec {
        collection: "docs".to_owned(),
        text_field: "body".to_owned(),
        query: query.clone(),
        columns: vec![
            column("made", "first"),
            column("_id", "_id"),
            column("made", "second"),
        ],
        snippets: vec![SearchSnippetProjection {
            field: "body".to_owned(),
            query,
            output_name: "part".to_owned(),
        }],
        score_column: "s".to_owned(),
        residual_filter: None,
        limit: None,
        offset: 0,
    }
}

#[test]
fn should_test_a_condition_on_a_row_of_its_own_columns() {
    // Arrange
    let condition = Expr::Binary {
        left: Box::new(Expr::Column("docs.size".to_owned())),
        op: BinaryOp::Gt,
        right: Box::new(Expr::IntegerLiteral(1)),
    };
    let (controls, functions) = (controls(), HashMap::new());
    let evaluation = Evaluation {
        session: None,
        user_functions: &functions,
        params: &[],
        controls: &controls,
    };
    let payload = json!({"body": "alpha", "made": "2026-01-02", "size": 2});

    // Act
    let rows = ConditionRows::new(Some(&condition), Some(&schema()), evaluation).expect("rows");

    // Assert
    let row = rows.rows.row("a", &payload);
    let names = row.entries().iter().map(|(name, _)| name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["_id", "size"]);
    assert!(rows.holds("a", &payload).expect("condition"));
}

#[test]
fn should_put_the_columns_of_a_found_row_in_the_order_of_the_query() {
    // Arrange
    let (controls, spec, schema) = (controls(), spec(), schema());
    let output = OutputRows::new(&spec, Some(&schema), &controls).expect("output");
    let payload = json!({"body": "alpha", "made": "2026-01-02", "size": 2});
    let search = filter::PreparedSearch::Terms(vec!["alpha".to_owned()]);
    let made = scan::RowTemplate::whole(Some(&schema))
        .row("a", &payload)
        .get("made")
        .cloned()
        .expect("made");

    // Act
    let row = output.row(("a", &payload), 1.5, (&search, &AnalyzerConfig::default()));

    // Assert
    let names = row.entries().iter().map(|(name, _)| name.as_str());
    assert_eq!(
        names.collect::<Vec<_>>(),
        ["first", "_id", "second", "part", "s"]
    );
    let values = row.into_values();
    assert_eq!(
        values[..3],
        [made.clone(), Value::String("a".to_owned()), made]
    );
    assert_eq!(values[4], Value::Float64(1.5));
}

#[test]
fn should_reserve_at_least_the_memory_of_a_found_row() {
    // Arrange
    let (controls, spec, schema) = (controls(), spec(), schema());
    let output = OutputRows::new(&spec, Some(&schema), &controls).expect("output");
    let payload = json!({"body": "beta ".repeat(200), "made": "2026-01-02", "size": 2});
    let search = filter::PreparedSearch::Terms(vec!["alpha".to_owned()]);

    // Act
    let reserved = output.row_bytes("a", &payload).expect("row bytes");

    // Assert
    let row = output.row(("a", &payload), 1.5, (&search, &AnalyzerConfig::default()));
    assert!(reserved >= row.owned_body_bytes().expect("row body"));
}
