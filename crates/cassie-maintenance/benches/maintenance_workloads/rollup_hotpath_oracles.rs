use cassie_catalog::catalog::{RollupMeta, RollupState};
use cassie_core::types::DataType;
use cassie_maintenance::rollup_expression::{
    canonical_aggregate_expression, canonical_filter_expression,
};
use cassie_maintenance::rollups::aggregate_type::aggregate_result_type;
use cassie_maintenance::rollups::definition::{ensure_current_format, same_definition};
use cassie_maintenance::rollups::incremental::{
    daily_bucket_start, fallback_reason, FallbackReason, RefreshCheck,
};
use cassie_maintenance::rollups::output::{
    order_output_column, projection_output_column, AggregateColumn, OrderExpression, ProjectionItem,
};
use cassie_maintenance::rollups::row_identity::{stable_group_row_id, stable_row_id};
use cassie_sql::ast::Expr;
use cassie_sql::parser::parse_expression;
use serde_json::json;

pub const EXPRESSIONS: [(&str, [(&str, &str); 4]); 2] = [
    (
        "aggregate",
        [
            ("MAX(amount * 10)", "max((\"amount\" * 10))"),
            ("SUM(amount)", "sum(\"amount\")"),
            ("COUNT(*)", "count(*)"),
            ("MIN(\"odd\"\"name\")", "min(\"odd\"\"name\")"),
        ],
    ),
    (
        "predicate",
        [
            (
                "tenant = 'O''Reilly' AND amount >= 2",
                "((\"tenant\" = 'O''Reilly') AND (\"amount\" >= 2))",
            ),
            ("amount IS NOT NULL", "(\"amount\" IS NOT NULL)"),
            ("amount BETWEEN 2 AND 5", "(\"amount\" BETWEEN 2 AND 5)"),
            ("active IS NOT FALSE", "(\"active\" IS NOT FALSE)"),
        ],
    ),
];

pub struct ExpressionFixture {
    expression: Expr,
    expected: &'static str,
}

impl ExpressionFixture {
    pub fn new(source: &str, expected: &'static str) -> Self {
        Self {
            expression: parse_expression(source).expect("parse rollup expression"),
            expected,
        }
    }

    pub fn format(&self, aggregate: bool) -> Result<String, String> {
        if aggregate {
            let Expr::Function(function) = &self.expression else {
                panic!("fixture must be an aggregate");
            };
            canonical_aggregate_expression(function)
        } else {
            canonical_filter_expression(&self.expression)
        }
    }

    pub fn should_preserve_canonical_sql_and_parse_back(&self, aggregate: bool) {
        // Arrange
        let expected = self.expected;
        // Act
        let actual = self.format(aggregate).expect("representable expression");
        let reparsed = parse_expression(&actual).expect("canonical SQL parses");
        // Assert
        assert_eq!(actual, expected);
        assert!(self.expression.structurally_eq(&reparsed));
    }
}

pub const IDENTITIES: [(i64, i64, &str, &str, &str); 4] = [
    (
        -1,
        -86_400,
        "1969-12-31T00:00:00Z",
        "north",
        "rollup-key-5b22313936392d31322d33315430303a30303a30305a222c226e6f727468225d",
    ),
    (
        0,
        0,
        "1970-01-01T00:00:00Z",
        "west",
        "rollup-key-5b22313937302d30312d30315430303a30303a30305a222c2277657374225d",
    ),
    (
        86_401,
        86_400,
        "1970-01-02T00:00:00Z",
        "a\"b",
        "rollup-key-5b22313937302d30312d30325430303a30303a30305a222c22615c2262225d",
    ),
    (
        -86_401,
        -172_800,
        "1969-12-30T00:00:00Z",
        "é",
        "rollup-key-5b22313936392d31322d33305430303a30303a30305a222c22c3a9225d",
    ),
];

pub fn identity(meta: &RollupMeta, seconds: i64, partition: &str) -> Result<String, String> {
    stable_group_row_id(meta, daily_bucket_start(seconds), partition)
}

pub fn should_match_full_refresh_row_identity_across_the_epoch(meta: &RollupMeta) {
    // Arrange
    for (seconds, bucket, timestamp, partition, expected) in IDENTITIES {
        let payload = json!({"bucket": timestamp, "partition": partition, "n": 77});
        // Act
        let incremental = identity(meta, seconds, partition).expect("group identity");
        let full = stable_row_id(meta, &payload).expect("full refresh identity");
        // Assert
        assert_eq!(daily_bucket_start(seconds), bucket);
        assert_eq!(incremental, expected);
        assert_eq!(full, expected);
    }
    assert_eq!(
        stable_row_id(meta, &json!({"partition": "north"})).unwrap_err(),
        "rollup row is missing its bucket"
    );
    assert_eq!(
        stable_row_id(meta, &json!({"bucket": "1970-01-01T00:00:00Z"})).unwrap_err(),
        "rollup row is missing group key 'partition'"
    );
}

pub const TYPES: [(&str, Option<DataType>, DataType); 4] = [
    ("SuM", Some(DataType::SmallInt), DataType::BigInt),
    ("sum", Some(DataType::Float), DataType::Float),
    ("mIn", Some(DataType::Timestamp), DataType::Timestamp),
    ("COUNT", None, DataType::BigInt),
];

pub const GATES: [(RefreshCheck, Option<FallbackReason>); 4] = [
    (
        RefreshCheck::ChangeReport {
            row_count: 0,
            exceeded_limit: false,
        },
        Some(FallbackReason::ChangeReportUnavailable),
    ),
    (
        RefreshCheck::ChangeReport {
            row_count: 28,
            exceeded_limit: true,
        },
        Some(FallbackReason::ChangeReportLimit),
    ),
    (
        RefreshCheck::SourceGeneration {
            cursor_generation: 2,
            current_generation: 3,
        },
        None,
    ),
    (
        RefreshCheck::SourceGeneration {
            cursor_generation: u64::MAX,
            current_generation: 0,
        },
        Some(FallbackReason::GenerationGap),
    ),
];

pub fn definition_variants(meta: &RollupMeta) -> [RollupMeta; 4] {
    let mut refreshed = meta.clone();
    refreshed.refresh_cursor.source_generation = 77;
    refreshed.state = RollupState::Ready;
    let mut changed = refreshed.clone();
    "different_count".clone_into(&mut changed.aggregates[0].alias);
    let mut old = meta.clone();
    old.version = 0;
    let mut key_format = meta.clone();
    key_format.output_key_format = 0;
    [refreshed, changed, old, key_format]
}

pub fn should_compare_definition_fields_and_ignore_refresh_progress(
    original: &RollupMeta,
    variants: &[RollupMeta; 4],
) {
    // Arrange
    let expected_definitions = [(true, true), (true, false), (false, false), (true, false)];
    // Act
    let actual = variants.each_ref().map(|variant| {
        (
            ensure_current_format(variant).is_ok(),
            same_definition(original, variant),
        )
    });
    // Assert
    assert_eq!(actual, expected_definitions);
    assert_eq!(
        ensure_current_format(&variants[2]).unwrap_err(),
        "rollup 'daily' uses unsupported definition version 0; drop and recreate it"
    );
}

pub fn should_resolve_result_types_for_supported_aggregate_inputs() {
    // Arrange
    let cases = TYPES;
    // Act
    let actual = cases
        .each_ref()
        .map(|(name, argument, _)| aggregate_result_type(name, argument.clone()));
    // Assert
    assert_eq!(actual, cases.map(|(_, _, expected)| expected));
}

pub fn should_only_admit_incremental_refresh_at_the_expected_generation() {
    // Arrange
    let cases = GATES;
    // Act
    let actual = cases.map(|(check, _)| fallback_reason(check));
    // Assert
    assert_eq!(actual, cases.map(|(_, expected)| expected));
}

pub fn order_columns() -> [(OrderExpression, Option<&'static str>); 4] {
    [
        (OrderExpression::Bucket, Some("bucket")),
        (OrderExpression::Aggregate("count:*".to_owned()), Some("n")),
        (
            OrderExpression::Aggregate("max:amount".to_owned()),
            Some("high"),
        ),
        (OrderExpression::Aggregate("min:missing".to_owned()), None),
    ]
}

pub fn stored_column(
    order: &OrderExpression,
    columns: &[AggregateColumn<'static>; 4],
) -> Option<&'static str> {
    order_output_column("bucket", columns.iter().cloned(), order)
}

pub fn should_map_only_matching_rollup_outputs(
    orders: &[(OrderExpression, Option<&str>)],
    columns: &[AggregateColumn<'static>; 4],
) {
    // Arrange
    let projections = [
        ProjectionItem::Aggregate,
        ProjectionItem::Bucket("wrong".to_owned()),
        ProjectionItem::Bucket("bucket".to_owned()),
        ProjectionItem::Aggregate,
    ];
    let mut aliases = ["n", "total"].into_iter();
    // Act
    let projected =
        projections.map(|projection| projection_output_column("bucket", &mut aliases, &projection));
    // Assert
    assert_eq!(projected, [Some("n"), None, Some("bucket"), Some("total")]);
    for (order, expected) in orders {
        assert_eq!(stored_column(order, columns), *expected);
    }
}
