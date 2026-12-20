use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fmt::Write as _;
use std::time::Instant;

use cassie_core::catalog::declarations::IndexKind;
use cassie_planner::logical::{self, LogicalPlan};
use cassie_planner::physical::{
    AdaptiveExecutionLimits, OperatorFeedbackPlanDiagnostics, ReadOperatorCandidate,
    ReadOperatorSelection, ScalarIndexNullKeys, ScalarIndexPlanPath, ScalarIndexPlanShape,
};
use cassie_planner::{LiveCtes, SelectParts};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};
use cassie_runtime::CassieError;
use cassie_sql::ast::{BinaryOp, Expr, QueryStatement, SelectStatement};
use cassie_sql::catalog_declarations::IndexMeta;

use crate::planner_bench_support::{filter, index, statement};

fn logical_plan(sql: &str) -> LogicalPlan {
    logical::plan(&statement(sql)).expect("valid benchmark logical plan")
}

pub(super) const CTE_SCALES: [&str; 5] = [
    "empty",
    "mixed-16",
    "transitive-48",
    "scope-shadow",
    "budget-refusal",
];

pub(super) struct CteFixture {
    pub select: SelectStatement,
    pub expected: Vec<bool>,
    pub budget: usize,
    pub rejected: bool,
}

pub(super) fn cte_fixture(scale: &str) -> CteFixture {
    let (sql, expected, budget) = match scale {
        "empty" => ("SELECT 1".to_owned(), vec![], 1),
        "scope-shadow" => (
            "WITH hidden AS (SELECT 1 AS id), visible AS (SELECT 2 AS id) \
             SELECT id, (WITH hidden AS (SELECT 3 AS id) SELECT id FROM hidden) FROM visible"
                .to_owned(),
            vec![false, true],
            1 << 20,
        ),
        "mixed-16" | "transitive-48" | "budget-refusal" => {
            let (count, chain, budget) = match scale {
                "transitive-48" => (48, true, 1 << 20),
                "budget-refusal" => (16, false, 1),
                _ => (16, false, 1 << 20),
            };
            let mut sql = "WITH ".to_owned();
            for position in 0..count {
                if position != 0 {
                    sql.push_str(", ");
                }
                if chain && position > 0 {
                    write!(sql, "c{position} AS (SELECT id FROM c{})", position - 1)
                        .expect("write CTE definition");
                } else {
                    write!(sql, "c{position} AS (SELECT {position} AS id)")
                        .expect("write CTE definition");
                }
            }
            write!(sql, " SELECT id FROM c{}", count - 1).expect("write CTE consumer");
            let expected = (0..count)
                .map(|position| chain || position + 1 == count)
                .collect();
            (sql, expected, budget)
        }
        _ => unreachable!("unknown CTE scale"),
    };
    let QueryStatement::Select(select) = statement(&sql) else {
        panic!("expected benchmark SELECT");
    };
    CteFixture {
        select: *select,
        expected,
        budget,
        rejected: scale == "budget-refusal",
    }
}

pub(super) fn cte_controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

pub(super) fn should_match_live_ctes_and_release_request_memory(fixture: &CteFixture) {
    // Arrange
    let parts = SelectParts::of(&fixture.select);
    let controls = cte_controls(fixture.budget);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    // Act
    let result = cassie_planner::used(&parts, &controls);
    // Assert
    if fixture.rejected {
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    } else {
        let live: LiveCtes = result.expect("valid CTE graph");
        for (position, expected) in fixture.expected.iter().enumerate() {
            assert_eq!(live.contains(position), *expected, "CTE {position}");
        }
        assert_eq!(
            controls.current_query_memory_bytes(),
            fixture.expected.len()
        );
    }
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

pub(super) fn bound_cases() -> [(Option<Expr<()>>, Option<i64>); 8] {
    [
        (Some(Expr::IntegerLiteral(0)), Some(0)),
        (Some(Expr::IntegerLiteral(47)), Some(47)),
        (Some(Expr::IntegerLiteral(i64::MAX)), Some(i64::MAX)),
        (Some(Expr::IntegerLiteral(-7)), None),
        (Some(Expr::Null), None),
        (Some(Expr::Param(0)), None),
        (Some(Expr::NumberLiteral(1.25)), None),
        (None, None),
    ]
}

pub(super) fn admission_cases() -> [(Expr<()>, bool); 8] {
    let nested = |depth| {
        (0..depth).fold(Expr::IntegerLiteral(1), |left, _| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::Add,
            right: Box::new(Expr::IntegerLiteral(1)),
        })
    };
    [
        (Expr::IntegerLiteral(0), true),
        (Expr::Param(0), true),
        (Expr::Null, true),
        (nested(16), true),
        (nested(128), true),
        (nested(129), false),
        (Expr::Column("n".into()), false),
        (Expr::StringLiteral("5".into()), false),
    ]
}

pub(super) fn should_check_literal_answers<I, O: Debug + PartialEq>(
    cases: &[(I, O)],
    evaluate: impl Fn(&I) -> O,
) {
    for (position, (input, expected)) in cases.iter().enumerate() {
        // Arrange
        let input = std::hint::black_box(input);
        // Act
        let actual = evaluate(input);
        // Assert
        assert_eq!(&actual, expected, "fixture {position}");
    }
}

pub(super) const SCALAR_SCALES: [&str; 6] = [
    "seek",
    "prefix",
    "composite-range",
    "nullable-topk",
    "nullable-refusal",
    "expression-equality",
];

pub(super) struct ScalarFixture {
    pub plan: LogicalPlan,
    pub index: IndexMeta,
    pub not_null: BTreeSet<String>,
    pub expected: Option<ScalarIndexPlanShape>,
}

pub(super) fn scalar_fixture(scale: &str) -> ScalarFixture {
    use ScalarIndexNullKeys::{Excluded, SortAfterLimit};
    use ScalarIndexPlanPath::{IndexSeek, OrderedBoundedScan, PrefixScan, RangeScan};
    let (query, keys, not_null, expected): (_, &[_], BTreeSet<String>, _) = match scale {
        "seek" => (
            "SELECT k FROM records WHERE k = 7",
            &["k"],
            BTreeSet::new(),
            Some((IndexSeek, 1, None, 0, false, false, Excluded)),
        ),
        "prefix" => (
            "SELECT k FROM records WHERE k = 9",
            &["k", "score"],
            BTreeSet::from(["score".into()]),
            Some((PrefixScan, 1, None, 0, false, false, Excluded)),
        ),
        "composite-range" => (
            "SELECT k, score FROM records WHERE k = 7 AND score >= 10 AND score < 20 ORDER BY score DESC LIMIT 8",
            &["k", "score"],
            BTreeSet::new(),
            Some((RangeScan, 1, Some(1), 1, true, true, Excluded)),
        ),
        "nullable-topk" => (
            "SELECT score FROM records ORDER BY score LIMIT 8",
            &["score"],
            BTreeSet::new(),
            Some((OrderedBoundedScan, 0, None, 1, false, true, SortAfterLimit)),
        ),
        "nullable-refusal" => (
            "SELECT score FROM records ORDER BY score DESC LIMIT 8",
            &["score"],
            BTreeSet::new(),
            None,
        ),
        "expression-equality" => (
            "SELECT score FROM records WHERE score + 1 = 8",
            &[],
            BTreeSet::new(),
            Some((IndexSeek, 1, None, 0, false, false, Excluded)),
        ),
        _ => unreachable!("unknown scalar scale"),
    };
    let mut index = index("candidate", keys, IndexKind::Scalar);
    if scale == "expression-equality" {
        // This is the persisted expression-key form consumed by the planner.
        let expression = Expr::<()>::Binary {
            left: Box::new(Expr::Column("score".into())),
            op: BinaryOp::Add,
            right: Box::new(Expr::IntegerLiteral(1)),
        };
        index
            .expressions
            .push(serde_json::to_string(&expression).expect("encode expression key"));
    }
    ScalarFixture {
        plan: logical_plan(query),
        index,
        not_null,
        expected: expected.map(
            |(
                path,
                equality_prefix_len,
                range_field_index,
                order_columns_used,
                reverse,
                order_satisfied,
                null_keys,
            )| ScalarIndexPlanShape {
                path,
                equality_prefix_len,
                range_field_index,
                order_columns_used,
                order_by_row_id: false,
                reverse,
                order_satisfied,
                null_keys,
            },
        ),
    }
}

pub(super) fn should_prove_each_scalar_access_shape(fixture: &ScalarFixture) {
    // Arrange
    let ScalarFixture {
        plan,
        index,
        not_null,
        expected,
    } = fixture;
    // Act
    let actual = cassie_planner::physical::scalar_index_plan_shape(plan, index, not_null);
    // Assert
    assert_eq!(&actual, expected);
}

pub(super) fn partial_fixture(matched: bool) -> (LogicalPlan, IndexMeta, Expr<()>) {
    let mut index = index("live_keys", &["k"], IndexKind::Scalar);
    let predicate = filter("SELECT k FROM records WHERE active = TRUE");
    index.predicate = Some(serde_json::to_string(&predicate).expect("encode index predicate"));
    let (query, residual) = if matched {
        (
            "SELECT k FROM records WHERE active = TRUE AND (k >= 7 AND k < 40)",
            "SELECT k FROM records WHERE k >= 7 AND k < 40",
        )
    } else {
        (
            "SELECT k FROM records WHERE active = TRUE OR (k >= 7 AND k < 40)",
            "SELECT k FROM records WHERE active = TRUE OR (k >= 7 AND k < 40)",
        )
    };
    (logical_plan(query), index, filter(residual))
}

pub(super) fn should_discharge_only_an_exact_conjunct(
    plan: &LogicalPlan,
    index: &IndexMeta,
    residual: &Expr<()>,
    matched: bool,
) {
    // Arrange
    assert!(index.predicate.is_some());
    // Act
    let actual = cassie_planner::physical::partial_index::access_plan(plan, index);
    // Assert
    assert_eq!(matches!(actual, Cow::Owned(_)), matched);
    assert!(actual
        .filter
        .as_ref()
        .is_some_and(|filter| filter.structurally_eq(residual)));
}

pub(super) fn adaptive_fixture(
    allowed: bool,
) -> (
    ReadOperatorSelection,
    OperatorFeedbackPlanDiagnostics,
    AdaptiveExecutionLimits,
) {
    let candidates = vec![
        ReadOperatorCandidate {
            label: "row_scan".into(),
            selected_index: None,
            operator_family: "row_scan",
            estimated_rows: 2_000,
            base_cost: 2_000,
            base_selected: true,
            index: None,
        },
        ReadOperatorCandidate {
            label: "index:by_key".into(),
            selected_index: Some("by_key".into()),
            operator_family: "index_read",
            estimated_rows: 800,
            base_cost: 800,
            base_selected: false,
            index: Some(index("by_key", &["k"], IndexKind::Scalar)),
        },
    ];
    let selection = ReadOperatorSelection {
        base_selected_index: None,
        candidates,
    };
    let feedback = OperatorFeedbackPlanDiagnostics {
        state: "used".into(),
        base_selected_cost: 2_000,
        adjusted_selected_cost: 800,
        confidence_bps: if allowed { 7_500 } else { 7_499 },
        ..OperatorFeedbackPlanDiagnostics::default()
    };
    let limits = AdaptiveExecutionLimits {
        enabled: true,
        min_cost_savings_bps: 6_000,
        min_confidence_bps: 7_500,
    };
    (selection, feedback, limits)
}

pub(super) fn should_switch_only_when_feedback_meets_the_guard(
    selection: &ReadOperatorSelection,
    feedback: &OperatorFeedbackPlanDiagnostics,
    limits: AdaptiveExecutionLimits,
    allowed: bool,
) {
    // Arrange
    let proposal = Some("by_key".to_owned());
    // Act
    let (index, proof) = cassie_planner::physical::select_adaptive_read_operator(
        selection, proposal, feedback, limits,
    );
    // Assert
    assert_eq!(index.as_deref(), allowed.then_some("by_key"));
    assert_eq!(proof.guard_passed, allowed);
    assert_eq!(proof.candidates, ["row_scan", "index:by_key"]);
    if allowed {
        assert_eq!(proof.reason, "selected_operator_feedback");
        assert_eq!(proof.guard, "operator_feedback_cost_savings_bps:6000>=6000");
    } else {
        assert_eq!(proof.reason, "confidence_guard_failed");
        assert_eq!(proof.guard, "operator_feedback_confidence_bps:7499>=7500");
    }
}
