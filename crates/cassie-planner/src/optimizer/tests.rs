//! Exact join-cost observations exercise the same routines used by optimization.

use super::inputs;
use super::inputs::JoinInputs;
use super::test_support as fixture;
use super::InnerJoinTerms;
use cassie_sql::ast::{BinaryOp, Expr, JoinKind, QuerySource};

const STAR: &str = "SELECT a.id FROM a JOIN c ON a.id=c.ak JOIN b ON b.id=c.bk";

fn equality(left: &str, right: &str) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column(left.to_owned())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Column(right.to_owned())),
    }
}

fn observed_cost(sql: &str, stats: &fixture::Stats, order: &[&str]) -> u128 {
    let source = fixture::source(sql);
    let terms = InnerJoinTerms::from_source(&source).expect("eligible source");
    let inputs = inputs::resolve(&terms.relations, &terms.predicates, stats);
    let indices = order
        .iter()
        .map(|name| {
            terms
                .relations
                .iter()
                .position(|source| {
                    matches!(source, QuerySource::Collection(path) if path.as_str() == *name)
                })
                .expect("order names an input relation")
        })
        .collect::<Vec<_>>();
    // This calls the actual runtime routine, not a second cost oracle.
    super::join_order_cost(&indices, &inputs)
}

#[test]
fn should_observe_the_ndv_cost_of_a_selective_star_order() {
    // Arrange
    let stats = fixture::star_stats(true);

    // Act
    let cost = observed_cost(STAR, &stats, &["a", "c", "b"]);

    // Assert
    assert_eq!(cost, 30);
}

#[test]
fn should_apply_only_one_ready_equality_reduction_per_extension() {
    // Arrange
    let stats = fixture::star_stats(true);
    let sql =
        "SELECT a.id FROM a JOIN c ON a.id=c.ak AND c.ak=a.id JOIN b ON b.id=c.bk AND a.id=b.id";

    // Act
    let cost = observed_cost(sql, &stats, &["a", "c", "b"]);

    // Assert
    assert_eq!(cost, 30);
}

#[test]
fn should_wait_for_all_relations_of_the_owning_on_expression() {
    // Arrange
    let stats = fixture::star_stats(true);
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON b.id=c.bk AND a.id=c.ak";

    // Act
    let cost = observed_cost(sql, &stats, &["a", "c", "b"]);

    // Assert
    assert_eq!(cost, 11_010);
}

#[test]
fn should_keep_known_parent_selectivity_beside_a_correlated_on() {
    // Arrange
    let stats = fixture::correlated_on_stats();

    // Act
    let cost = observed_cost(
        fixture::CORRELATED_ON_SQL,
        &stats,
        &["probe_a_c", "probe_b_a", "probe_c_b"],
    );

    // Assert
    assert_eq!(cost, 6);
}

#[test]
fn should_decline_unsupported_equality_edges() {
    // Arrange
    let stats = fixture::star_stats(true);
    let predicates = [
        "a.id=c.ak OR a.id=c.ak",
        "CAST(a.id AS BIGINT)=c.ak",
        "abs(a.id)=c.ak",
    ];

    // Act
    for predicate in predicates {
        let sql = format!("SELECT a.id FROM a JOIN c ON {predicate} JOIN b ON b.id=c.bk");
        let cost = observed_cost(&sql, &stats, &["a", "c", "b"]);

        // Assert
        assert_eq!(cost, 11_010, "{predicate}");
    }
}

#[test]
fn should_decline_selectivity_for_an_ambiguous_column_qualifier() {
    // Arrange
    let stats = fixture::Stats::from([
        ("s1.doc".to_string(), fixture::collection(10, &[("id", 10)])),
        (
            "s2.doc".to_string(),
            fixture::collection(1_000, &[("id", 1_000)]),
        ),
        ("z".to_string(), fixture::collection(100, &[("id", 100)])),
    ]);
    let sql =
        "SELECT s1.doc.id FROM s1.doc JOIN s2.doc ON doc.id=s2.doc.id JOIN z ON z.id=s2.doc.id";

    // Act
    let cost = observed_cost(sql, &stats, &["s1.doc", "s2.doc", "z"]);

    // Assert
    assert_eq!(cost, 11_010);
}

fn reference_order(inputs: &JoinInputs) -> Vec<usize> {
    let mut order = (0..inputs.rows.len()).collect::<Vec<_>>();
    let mut best = None;
    loop {
        let rank = (
            super::join_order_cost(&order, inputs),
            order
                .iter()
                .map(|&index| inputs.labels[index].as_str())
                .collect::<Vec<_>>(),
            order.clone(),
        );
        if best.as_ref().is_none_or(|prior| rank < *prior) {
            best = Some(rank);
        }
        // Generate complete orders independently of the optimizer DFS.
        let Some(pivot) = order.windows(2).rposition(|pair| pair[0] < pair[1]) else {
            return best.expect("at least one complete order").2;
        };
        let swap = (pivot + 1..order.len())
            .rfind(|&index| order[index] > order[pivot])
            .expect("pivot has a larger successor");
        order.swap(pivot, swap);
        order[pivot + 1..].reverse();
    }
}

#[test]
fn should_rebuild_the_full_order_selected_by_whole_on_costs() {
    // Arrange
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON b.id=c.bk AND a.id=c.ak JOIN d ON c.ak=d.id";
    let mut stats = fixture::star_stats(true);
    stats.insert("d".to_owned(), fixture::collection(5, &[("id", 5)]));
    let source = fixture::source(sql);
    let terms = InnerJoinTerms::from_source(&source).expect("eligible source");
    let inputs = inputs::resolve(&terms.relations, &terms.predicates, &stats);

    // Act
    let reference = terms.rebuild(&reference_order(&inputs), &inputs);
    let optimized = super::optimize_inner_joins(source, &stats);

    // Assert
    assert_eq!(
        serde_json::to_value(optimized).expect("serialized optimized source"),
        serde_json::to_value(reference).expect("serialized reference source"),
    );
}

#[test]
fn should_ceil_a_fitting_u128_product_without_an_overflowing_addition() {
    // Arrange
    let stats = fixture::Stats::from([
        (
            "a".to_owned(),
            fixture::collection(u64::MAX, &[("id", 1), ("join_key", 10)]),
        ),
        ("b".to_owned(), fixture::collection(274_177, &[("id", 1)])),
        (
            "c".to_owned(),
            fixture::collection(67_280_421_310_721, &[("join_key", 10)]),
        ),
    ]);
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON a.join_key=c.join_key";

    // Act
    let cost = observed_cost(sql, &stats, &["a", "b", "c"]);

    // Assert
    // The row counts multiply to u128::MAX; raw + divisor - 1 overflows.
    assert_eq!(cost, 34_028_236_692_098_904_037_734_102_280_619_518_616);
}

#[test]
fn should_fall_back_for_the_whole_order_when_a_prefix_product_overflows() {
    // Arrange
    let stats = fixture::Stats::from([
        ("a".to_owned(), fixture::collection(u64::MAX, &[("id", 1)])),
        ("b".to_owned(), fixture::collection(u64::MAX, &[("id", 1)])),
        ("c".to_owned(), fixture::collection(u64::MAX, &[("id", 1)])),
    ]);
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON b.id=c.id";

    // Act
    let cost = observed_cost(sql, &stats, &["a", "b", "c"]);

    // Assert
    assert_eq!(cost, u128::MAX);
}

#[test]
fn should_fall_back_for_the_whole_order_when_the_cost_sum_overflows() {
    // Arrange
    let stats = fixture::Stats::from([
        ("a".to_owned(), fixture::collection(u64::MAX, &[("id", 1)])),
        ("b".to_owned(), fixture::collection(274_177, &[("id", 1)])),
        (
            "c".to_owned(),
            fixture::collection(67_280_421_310_721, &[("id", 1)]),
        ),
    ]);
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON b.id=c.id";

    // Act
    let cost = observed_cost(sql, &stats, &["a", "b", "c"]);

    // Assert
    assert_eq!(cost, u128::MAX);
}

#[test]
fn should_preserve_input_index_order_when_costs_tie_for_duplicate_labels() {
    // Arrange
    let inputs = JoinInputs {
        rows: vec![1; 4],
        labels: ["z", "a", "z", "b"].map(str::to_owned).into(),
        predicates: Vec::new(),
    };

    // Act
    let selected = super::enumerate_join_order(&inputs);

    // Assert
    assert_eq!(selected, reference_order(&inputs));
    assert_eq!(selected, [1, 3, 0, 2]);
}

#[test]
fn should_keep_legacy_fallback_for_complete_orders_with_checked_overflow() {
    // Arrange
    let product = fixture::Stats::from([
        (
            "a".to_owned(),
            fixture::collection(u64::MAX, &[("id", u64::MAX)]),
        ),
        ("b".to_owned(), fixture::collection(u64::MAX, &[("id", 1)])),
        ("c".to_owned(), fixture::collection(2, &[("id", 1)])),
    ]);
    let sum = fixture::Stats::from([
        (
            "a".to_owned(),
            fixture::collection(u64::MAX, &[("id", u64::MAX)]),
        ),
        ("b".to_owned(), fixture::collection(274_177, &[])),
        ("c".to_owned(), fixture::collection(67_280_421_310_721, &[])),
        ("d".to_owned(), fixture::collection(7, &[("id", 7)])),
    ]);
    let cases = [
        (
            "SELECT a.id FROM a JOIN b ON a.id=b.id JOIN c ON a.id=c.id",
            product,
            &[1, 2, 0][..],
        ),
        (
            "SELECT a.id FROM a JOIN b ON TRUE JOIN c ON TRUE JOIN d ON a.id=d.id",
            sum,
            &[0, 1, 2, 3][..],
        ),
    ];

    // Act
    for (sql, stats, overflow_order) in cases {
        let source = fixture::source(sql);
        let terms = InnerJoinTerms::from_source(&source).expect("eligible source");
        let inputs = inputs::resolve(&terms.relations, &terms.predicates, &stats);
        let selected = super::enumerate_join_order(&inputs);

        // Assert
        assert_eq!(super::join_order_cost(overflow_order, &inputs), u128::MAX);
        assert!(super::join_order_cost(&selected, &inputs) < u128::MAX);
        assert_eq!(selected, reference_order(&inputs), "{sql}");
    }
}

#[test]
fn should_select_the_skewed_row_count_order_without_scoring_each_prefix() {
    // Arrange
    let inputs = JoinInputs {
        rows: vec![5, 2, 4, 1, 3, 8, 76, 4],
        labels: ["k", "d", "same", "a", "m", "c", "x", "same"]
            .map(str::to_owned)
            .into(),
        predicates: Vec::new(),
    };
    let expected = reference_order(&inputs);
    CHECKED_STEPS.with(|steps| steps.set(Some(0)));

    // Act
    let selected = super::enumerate_join_order(&inputs);
    let steps = CHECKED_STEPS.with(std::cell::Cell::take);

    // Assert
    assert_eq!(selected, [3, 1, 4, 2, 7, 0, 5, 6]);
    assert_eq!(selected, expected);
    assert_eq!(steps, Some(0));
}

#[test]
fn should_order_row_count_inputs_by_labels_only_when_the_minimum_saturates() {
    let cases = [
        (
            [u64::MAX, u64::MAX, 1, 1, 1],
            ["a", "a", "z", "b", "z"],
            [3, 2, 4, 0, 1],
            false,
        ),
        (
            [u64::MAX, 274_177, 67_280_421_310_721, 1, 1],
            ["x", "a", "x", "b", "a"],
            [1, 4, 3, 0, 2],
            true,
        ),
    ];
    for (rows, labels, expected, minimum_saturates) in cases {
        // Arrange
        let inputs = JoinInputs {
            rows: rows.into(),
            labels: labels.map(str::to_owned).into(),
            predicates: Vec::new(),
        };
        let reference = reference_order(&inputs);

        // Act
        let selected = super::enumerate_join_order(&inputs);
        let cost = super::join_order_cost(&selected, &inputs);

        // Assert
        assert_eq!(selected, expected);
        assert_eq!(selected, reference);
        assert_eq!(super::join_order_cost(&[0, 1, 2, 3, 4], &inputs), u128::MAX);
        assert_eq!(cost == u128::MAX, minimum_saturates);
    }
}

#[test]
fn should_use_label_order_when_the_minimum_equals_u128_max_exactly() {
    // Arrange
    let inputs = JoinInputs {
        rows: vec![
            65_535, 65_536, 65_536, 65_536, 65_536, 65_536, 65_536, 65_536,
        ],
        labels: ["h", "g", "f", "e", "d", "c", "b", "a"]
            .map(str::to_owned)
            .into(),
        predicates: Vec::new(),
    };
    let row_count_order = [0, 1, 2, 3, 4, 5, 6, 7];

    // Act
    let selected = super::enumerate_join_order(&inputs);
    let checked_minimum = row_count_order.iter().copied().enumerate().try_fold(
        super::cost::CheckedPrefix::empty(),
        |score, (position, index)| score.extend(&row_count_order[..position], index, &inputs),
    );

    // Assert
    assert_eq!(
        checked_minimum.expect("the minimum fits exactly").total,
        u128::MAX
    );
    assert_eq!(selected, [7, 6, 5, 4, 3, 2, 1, 0]);
}

#[test]
fn should_score_selective_orders_with_a_deferred_whole_on() {
    // Arrange
    let sql = "SELECT a.id FROM a JOIN b ON a.id=b.id AND flag=TRUE \
               JOIN c ON TRUE JOIN d ON TRUE JOIN e ON a.id=e.id";
    let stats = fixture::Stats::from([
        ("a".to_owned(), fixture::collection(2, &[("id", 2)])),
        ("b".to_owned(), fixture::collection(3, &[])),
        ("c".to_owned(), fixture::collection(100, &[])),
        ("d".to_owned(), fixture::collection(1_000, &[])),
        (
            "e".to_owned(),
            fixture::collection(10_000, &[("id", 10_000)]),
        ),
    ]);
    let source = fixture::source(sql);
    let terms = InnerJoinTerms::from_source(&source).expect("eligible source");
    let inputs = inputs::resolve(&terms.relations, &terms.predicates, &stats);
    let expected = terms.rebuild(&reference_order(&inputs), &inputs);
    CHECKED_STEPS.with(|steps| steps.set(Some(0)));

    // Act
    let optimized = super::optimize_inner_joins(source, &stats);
    let steps = CHECKED_STEPS.with(std::cell::Cell::take);

    // Assert
    assert!(inputs
        .predicates
        .iter()
        .any(|term| !term.equalities.is_empty()));
    assert!(steps.is_some_and(|count| count > 0));
    assert_eq!(super::join_order(&optimized), ["a", "e", "b", "c", "d"]);
    assert_eq!(
        serde_json::to_value(optimized).expect("serialized optimized source"),
        serde_json::to_value(expected).expect("serialized reference source"),
    );
}

#[test]
fn should_score_each_exhaustive_join_prefix_once() {
    // Arrange
    let inputs = JoinInputs {
        rows: vec![4; 4],
        labels: ["d", "c", "b", "a"].map(str::to_owned).into(),
        predicates: Vec::new(),
    };
    CHECKED_STEPS.with(|steps| steps.set(Some(0)));

    // Act
    let selected = super::enumerate_join_order(&inputs);
    let steps = CHECKED_STEPS.with(std::cell::Cell::take);

    // Assert
    assert_eq!(selected, [3, 2, 1, 0]);
    assert_eq!(steps, Some(4 + 12 + 24 + 24));
}

fn chosen_order(sql: &str, stats: &fixture::Stats) -> Vec<String> {
    let optimized = super::optimize_inner_joins(fixture::source(sql), stats);
    super::join_order(&optimized)
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// `f` refers to the small tables `p` and `r`, which have no condition in
/// common.
const FACTS: &str = "SELECT f.id FROM f JOIN r ON r.id=f.r_id JOIN p ON p.id=f.p_id";

/// Refs #2057.
#[test]
fn should_join_connected_tables_first_without_field_statistics() {
    // Arrange
    let stats = |facts, products, regions| {
        fixture::Stats::from([
            ("f".to_owned(), fixture::collection(facts, &[])),
            ("p".to_owned(), fixture::collection(products, &[])),
            ("r".to_owned(), fixture::collection(regions, &[])),
        ])
    };

    // Act
    let connected = chosen_order(FACTS, &stats(20_000, 2_000, 200));
    let cheaper_product = chosen_order(
        "SELECT f.id FROM f JOIN r ON TRUE JOIN p ON r.id=f.r_id AND p.id=f.p_id",
        &stats(1_000_000, 3, 2),
    );
    let unconnected = chosen_order(
        "SELECT f.id FROM f JOIN r ON TRUE JOIN p ON TRUE",
        &stats(20_000, 2_000, 200),
    );

    // Assert
    assert_eq!(connected, ["r", "f", "p"]);
    assert_eq!(cheaper_product, ["r", "p", "f"]);
    assert_eq!(unconnected, ["r", "p", "f"]);
}

/// Refs #2057.
#[test]
fn should_use_field_statistics_that_later_writes_made_a_little_older() {
    // Arrange
    let measured = |rows| {
        let mut facts = fixture::collection(10_000, &[("r_id", 100), ("p_id", 5_000)]);
        facts.row_count = rows;
        fixture::Stats::from([
            ("f".to_owned(), facts),
            ("p".to_owned(), fixture::collection(5_000, &[("id", 5_000)])),
            ("r".to_owned(), fixture::collection(100, &[("id", 100)])),
        ])
    };

    // Act
    let costs = [10_000, 10_100, 9_900, 30_000]
        .map(|rows| observed_cost(FACTS, &measured(rows), &["r", "f", "p"]));

    // Assert
    assert_eq!(costs, [20_100, 20_300, 19_900, 60_100]);
}

#[test]
fn should_keep_outer_join_trees_opaque_to_inner_reordering() {
    // Arrange
    let source = fixture::source("SELECT a.id FROM a LEFT JOIN c ON a.id=c.ak JOIN b ON b.id=c.bk");
    let before = serde_json::to_value(&source).expect("serialized original source");

    // Act
    let after = super::optimize_inner_joins(source, &fixture::star_stats(true));

    // Assert
    assert_eq!(
        serde_json::to_value(after).expect("serialized optimized source"),
        before,
    );
}

#[test]
fn should_keep_unknown_correlated_on_whole_until_all_inputs_exist() {
    // Arrange
    let source = fixture::source(fixture::CORRELATED_ON_SQL);
    let QuerySource::Join {
        on: original_on, ..
    } = &source
    else {
        panic!("original final join")
    };
    let expected_on = format!("{original_on:?}");
    let stats = fixture::correlated_on_stats();

    // Act
    let after = super::optimize_inner_joins(source, &stats);

    // Assert
    assert_eq!(
        super::join_order(&after),
        ["probe_a_c", "probe_b_a", "probe_c_b"]
    );
    let QuerySource::Join { left, on, .. } = &after else {
        panic!("reordered final join")
    };
    let QuerySource::Join { on: first_on, .. } = left.as_ref() else {
        panic!("reordered prefix join")
    };
    assert!(!format!("{first_on:?}").contains(&expected_on));
    assert!(format!("{on:?}").contains(&expected_on));
}

#[test]
fn should_bind_only_qualified_equalities_between_the_current_join_sides() {
    // Arrange
    let within_left = equality("a.id", "b.id");
    let crossing = equality("a.id", "c.id");
    let reversed = equality("c.id", "b.id");
    let unqualified = equality("id", "c.id");
    let terms = [&within_left, &crossing, &reversed, &unqualified];
    let left_names = ["a", "b"].map(str::to_owned);
    let right_names = ["c".to_owned()];
    let mut kind = JoinKind::Cross;
    let mut on = Expr::BoolLiteral(true);
    // The last selected term seeds the existing predicate fold.
    let expected = Expr::Binary {
        left: Box::new(reversed.clone()),
        op: BinaryOp::And,
        right: Box::new(crossing.clone()),
    };

    // Act
    super::bind_cross_join_equalities(&mut kind, &mut on, &terms, &left_names, &right_names);

    // Assert
    assert_eq!(kind, JoinKind::Inner);
    assert!(on.structurally_eq(&expected));
}

std::thread_local! {
    static CHECKED_STEPS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(super) fn record_checked_step() {
    CHECKED_STEPS.with(|steps| {
        if let Some(count) = steps.get() {
            steps.set(Some(count + 1));
        }
    });
}

#[test]
fn should_rebuild_outermost_relation_first_in_a_cyclic_join_permutation() {
    // Arrange
    let source = fixture::source(STAR);
    let terms = InnerJoinTerms::from_source(&source).expect("eligible source");
    let inputs = inputs::resolve(
        &terms.relations,
        &terms.predicates,
        &fixture::star_stats(true),
    );
    // Act
    let rebuilt = terms.rebuild(&[2, 0, 1], &inputs);
    // Assert
    assert_eq!(super::join_order(&rebuilt), ["b", "a", "c"]);
    let QuerySource::Join { left, on, .. } = rebuilt else {
        panic!("expected outer join node")
    };
    assert!(matches!(
        *left,
        QuerySource::Join {
            on: Expr::BoolLiteral(true),
            ..
        }
    ));
    assert!(matches!(
        on,
        Expr::Binary {
            op: BinaryOp::And,
            ..
        }
    ));
}

#[test]
fn should_exclude_single_row_sources_from_reorderable_inputs() {
    // Arrange
    let source = QuerySource::<()>::SingleRow;
    // Act
    let terms = InnerJoinTerms::from_source(&source);
    // Assert
    assert!(terms.is_none());
}

#[test]
fn should_keep_the_order_of_a_join_that_names_a_relation_twice() {
    // Arrange
    let source = fixture::source("SELECT 1 FROM c JOIN a ON a.id=c.ak JOIN c ON c.bk=a.id");
    let stats = fixture::star_stats(true);

    // Act
    let after = super::optimize_inner_joins(source, &stats);

    // Assert
    assert_eq!(super::join_order(&after), ["c", "a", "c"]);
}
