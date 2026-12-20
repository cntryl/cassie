use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use cassie_core::catalog::declarations::IndexKind;
use cassie_core::catalog::storage_metadata::{
    CollectionCardinalityStats, FieldCardinalityStats, IndexCardinalityStats,
};
use cassie_planner::logical;
use cassie_planner::optimizer::optimize_inner_joins;
use cassie_planner::physical::{self, Operator, PhysicalPlan, ReadAccessPath};
use cassie_sql::ast::{QuerySource, QueryStatement, SetOperator};
use cassie_sql::catalog_declarations::IndexMeta;

use crate::planner_bench_support::{filter, index, statement};

pub(super) type Statistics = HashMap<String, CollectionCardinalityStats>;

pub(super) const JOIN_CASES: [(&str, usize, usize); 6] = [
    ("3-selective", 3, 48),
    ("6-connected", 6, 256),
    ("6-deferred-on", 6, 256),
    ("8-exhaustive", 8, 64),
    ("9-greedy", 9, 24),
    ("3-ineligible", 3, 128),
];

pub(super) struct JoinFixture {
    pub source: QuerySource,
    pub expected: QuerySource,
    pub stats: Statistics,
}

fn source(sql: &str) -> QuerySource {
    let QueryStatement::Select(select) = statement(sql) else {
        panic!("join fixture must be a SELECT");
    };
    select.source
}

fn stats(rows: u64, fields: &[(&str, u64)]) -> CollectionCardinalityStats {
    CollectionCardinalityStats {
        row_count: rows,
        hydrated: true,
        fields: fields
            .iter()
            .map(|(name, distinct)| {
                (
                    (*name).to_owned(),
                    FieldCardinalityStats {
                        non_null_count: rows,
                        distinct_count: *distinct,
                        sample_count: rows,
                        confidence: 100,
                        ..FieldCardinalityStats::default()
                    },
                )
            })
            .collect(),
        ..CollectionCardinalityStats::default()
    }
}

pub(super) fn join_fixture(scale: &str, count: usize) -> JoinFixture {
    if scale == "3-selective" {
        // With NDV reductions, a -> c -> b costs 10 + 10 + 10. Starting
        // with b or c already exceeds that cost, and a -> b is unconnected.
        return JoinFixture {
            source: source("SELECT a.id FROM b JOIN c ON b.id=c.bk JOIN a ON a.id=c.ak"),
            expected: source("SELECT a.id FROM a JOIN c ON a.id=c.ak JOIN b ON b.id=c.bk"),
            stats: HashMap::from([
                ("a".into(), stats(10, &[("id", 10)])),
                ("b".into(), stats(100, &[("id", 100)])),
                ("c".into(), stats(1_000, &[("ak", 1_000), ("bk", 1_000)])),
            ]),
        };
    }
    if scale == "3-ineligible" {
        let sql = "SELECT a.id FROM c JOIN b ON b.id=c.id LEFT JOIN a ON a.id=b.id";
        return JoinFixture {
            source: source(sql),
            expected: source(sql),
            stats: HashMap::from([
                ("a".into(), stats(10, &[])),
                ("b".into(), stats(100, &[])),
                ("c".into(), stats(1_000, &[])),
            ]),
        };
    }
    let deferred = scale == "6-deferred-on";
    let mut original = format!("SELECT j01.id FROM j{count:02}");
    let mut expected = "SELECT j01.id FROM j01".to_owned();
    for lower in (1..count).rev() {
        let upper = lower + 1;
        let extra = if deferred && lower == 1 {
            " AND flag = TRUE"
        } else {
            ""
        };
        write!(
            original,
            " JOIN j{lower:02} ON j{upper:02}.id=j{lower:02}.id{extra}"
        )
        .expect("write original join chain");
    }
    // Without NDVs, every order pays the full running product. Sorting
    // distinct positive counts ascending minimizes every prefix product.
    // The same ascending choice minimizes each greedy extension after 8.
    for upper in 2..=count {
        let lower = upper - 1;
        if deferred && upper == 2 {
            expected.push_str(" JOIN j02 ON TRUE");
        } else if deferred && upper == count {
            write!(expected, " JOIN j{upper:02} ON (j02.id=j01.id AND flag=TRUE) AND j{upper:02}.id=j{lower:02}.id")
                .expect("write joined and deferred predicate");
        } else {
            write!(
                expected,
                " JOIN j{upper:02} ON j{upper:02}.id=j{lower:02}.id"
            )
            .expect("write selected join chain");
        }
    }
    let stats = (1..=count)
        .map(|position| {
            let position = u64::try_from(position).expect("small join fixture");
            let rows = if scale == "8-exhaustive" {
                position.pow(3)
            } else {
                position
            } * 11;
            (format!("j{position:02}"), stats(rows, &[]))
        })
        .collect();
    JoinFixture {
        source: source(&original),
        expected: source(&expected),
        stats,
    }
}

pub(super) fn should_preserve_the_exact_reordered_on_tree(fixture: &JoinFixture) {
    // Arrange
    let expected = serde_json::to_value(&fixture.expected).expect("expected tree representation");
    // Act
    let actual = optimize_inner_joins(fixture.source.clone(), &fixture.stats);
    // Assert
    assert_eq!(
        serde_json::to_value(actual).expect("planned tree representation"),
        expected
    );
}

pub(super) const LOGICAL_CASES: [(&str, usize, usize); 3] = [
    ("set-and-order", 1, 128),
    ("wide-projection", 128, 32),
    ("named-command", 1, 128),
];

pub(super) fn logical_fixture(scale: &str) -> QueryStatement {
    match scale {
        "set-and-order" => statement(
            "WITH live AS (SELECT k FROM records WHERE k >= 2) SELECT k FROM live \
             UNION ALL SELECT k FROM archive ORDER BY k LIMIT 7 OFFSET 2",
        ),
        "wide-projection" => {
            let columns = (0..128)
                .map(|position| format!("f{position:03}"))
                .collect::<Vec<_>>()
                .join(", ");
            statement(&format!("SELECT {columns} FROM records WHERE f000 >= 10 ORDER BY f127 DESC LIMIT $1 OFFSET 3"))
        }
        "named-command" => {
            statement("CREATE TABLE records (id BIGINT PRIMARY KEY, score INT NOT NULL)")
        }
        _ => unreachable!("unknown logical fixture"),
    }
}

pub(super) fn should_plan_the_declared_shape(statement: &QueryStatement, scale: &str) {
    // Arrange
    let expected_width = if scale == "wide-projection" { 128 } else { 1 };
    // Act
    let plan = logical::plan(statement).expect("valid benchmark statement");
    // Assert
    if scale == "named-command" {
        assert!(matches!(
            plan.command,
            Some(logical::LogicalCommand::CreateTable(_))
        ));
        assert_eq!(plan.collection, "records");
        assert!(plan.projection.is_empty());
        return;
    }
    assert!(plan.command.is_none());
    assert_eq!(plan.projection.len(), expected_width);
    assert_eq!(plan.order.len(), 1);
    if scale == "set-and-order" {
        assert_eq!(plan.collection, "live");
        assert_eq!(plan.ctes.len(), 1);
        assert_eq!(plan.ctes[0].name, "live");
        let set = plan.set.as_deref().expect("UNION ALL plan");
        assert_eq!(set.operator, SetOperator::UnionAll);
        assert!(
            matches!(&set.right.source, QuerySource::Collection(name) if name.as_str() == "archive")
        );
        assert_eq!(plan.limit_value(), Some(7));
        assert_eq!(plan.offset_value(), Some(2));
    } else {
        assert_eq!(plan.collection, "records");
        assert!(plan.set.is_none());
        assert!(matches!(
            plan.limit.as_ref(),
            Some(cassie_sql::ast::Expr::Param(0))
        ));
        assert_eq!(plan.limit_value(), None);
        assert_eq!(plan.offset_value(), Some(3));
    }
}

pub(super) const PHYSICAL_CASES: [(&str, usize, usize); 8] = [
    ("scalar-skew", 32, 8),
    ("statistics-sparse", 2, 32),
    ("aggregate-eligible", 1, 32),
    ("aggregate-reject", 1, 32),
    ("column-batch", 1, 32),
    ("time-series-range", 1, 32),
    ("time-series-refusal", 1, 32),
    ("retrieval-flags", 0, 32),
];

pub(super) struct PhysicalFixture {
    pub statement: QueryStatement,
    pub indexes: Vec<IndexMeta>,
    pub stats: Statistics,
}

pub(super) fn physical_fixture(scale: &str, index_count: usize) -> PhysicalFixture {
    let (sql, indexes, statistics) = match scale {
        "scalar-skew" | "statistics-sparse" => {
            let mut indexes = (0..index_count)
                .map(|ordinal| index(&format!("by_key_{ordinal:02}"), &["k"], IndexKind::Scalar))
                .collect::<Vec<_>>();
            // Equivalent partial indexes are all eligible. Their stats, or
            // index-name tie breaking when stats are absent, determine rank.
            let predicate = serde_json::to_string(&filter(
                "SELECT k FROM records WHERE active = TRUE",
            )).expect("encoded partial-index predicate");
            for candidate in &mut indexes {
                candidate.predicate = Some(predicate.clone());
            }
            let mut rel = stats(10_000, &[("k", 100)]);
            for (ordinal, candidate) in indexes.iter().enumerate() {
                rel.indexes.insert(
                    CollectionCardinalityStats::scalar_index_key(&candidate.name),
                    IndexCardinalityStats { cardinality: if ordinal == 1 { 37 } else { 500 + u64::try_from(ordinal).expect("small index inventory") } },
                );
            }
            let statistics = if scale == "scalar-skew" {
                HashMap::from([("records".into(), rel)])
            } else {
                // A sparse catalog is a real absence of usable table stats.
                HashMap::new()
            };
            ("SELECT k FROM records WHERE k = 7 AND active = TRUE", indexes, statistics)
        }
        "aggregate-eligible" => (
            "SELECT SUM(score), COUNT(*) FROM records WHERE active = TRUE",
            vec![index("typed_columns", &["active", "score"], IndexKind::Column)],
            HashMap::new(),
        ),
        "aggregate-reject" => (
            "SELECT SUM(DISTINCT score), COUNT(*) FROM records WHERE active = TRUE",
            vec![index("typed_columns", &["active", "score"], IndexKind::Column)],
            HashMap::new(),
        ),
        "column-batch" => (
            "SELECT k, score FROM records WHERE score BETWEEN 10 AND 50 ORDER BY k LIMIT 8",
            vec![index("typed_columns", &["k", "score"], IndexKind::Column)],
            HashMap::new(),
        ),
        "time-series-range" => (
            "SELECT k, ts FROM records WHERE ts >= 10 AND ts < 50 ORDER BY ts LIMIT 8",
            vec![index("events", &["ts"], IndexKind::TimeSeries)],
            HashMap::new(),
        ),
        "time-series-refusal" => (
            "SELECT k, ts FROM records WHERE k >= 10 AND k < 50 LIMIT 8",
            vec![index("events", &["ts"], IndexKind::TimeSeries)],
            HashMap::new(),
        ),
        "retrieval-flags" => (
            "SELECT search_score(body, 'mars') FROM records WHERE search(body, 'mars') ORDER BY embedding <-> '[0.1, 0.2]' LIMIT 8",
            Vec::new(),
            HashMap::new(),
        ),
        _ => unreachable!("unknown physical fixture"),
    };
    PhysicalFixture {
        statement: statement(sql),
        indexes,
        stats: statistics,
    }
}

pub(super) fn plan_physical(fixture: &PhysicalFixture) -> PhysicalPlan {
    let logical = logical::plan(&fixture.statement).expect("logical benchmark input");
    physical::build_with_indexes_and_not_null_fields(
        logical,
        &fixture.indexes,
        &BTreeSet::new(),
        &fixture.stats,
    )
}

pub(super) fn should_select_the_declared_path_and_estimates(
    fixture: &PhysicalFixture,
    scale: &str,
) {
    // Arrange
    let expect_index = match scale {
        "scalar-skew" => Some("by_key_01"),
        "statistics-sparse" => Some("by_key_00"),
        "time-series-range" => Some("events"),
        _ => None,
    };
    // Act
    let plan = plan_physical(fixture);
    // Assert
    assert_eq!(plan.read.selected_index.as_deref(), expect_index);
    match scale {
        "scalar-skew" => {
            assert_eq!(plan.read.access_path, ReadAccessPath::IndexSeek);
            assert_eq!(plan.estimates.cost_source, "advanced_stats");
            assert_eq!(plan.estimates.scan_rows, 10_000);
            assert_eq!(plan.estimates.selected_cost, 37);
        }
        "statistics-sparse" => {
            assert_eq!(plan.read.access_path, ReadAccessPath::IndexSeek);
            assert_eq!(plan.estimates.cost_source, "conservative_default");
            assert_eq!(plan.estimates.scan_rows, 1_000);
            assert_eq!(plan.estimates.selected_cost, 1_000);
        }
        "aggregate-eligible" | "aggregate-reject" => {
            assert!(plan.operators.contains(&Operator::Aggregate));
            assert_eq!(plan.aggregate.acceleration, scale == "aggregate-eligible");
            assert_eq!(plan.estimates.aggregate_rows, 1);
        }
        "column-batch" => {
            assert_eq!(
                plan.read.column_batch_index.as_deref(),
                Some("typed_columns")
            );
            assert_eq!(plan.read.projected_scan_fields, ["k", "score"]);
        }
        "time-series-range" | "time-series-refusal" => {
            // Runtime applies the selected time-series route; the generic
            // scalar access-path enum reports collection scan at this layer.
            assert_eq!(plan.read.access_path, ReadAccessPath::CollectionScan);
            assert_eq!(plan.estimates.scan_rows, 1_000);
        }
        "retrieval-flags" => {
            assert!(plan.operators.contains(&Operator::VectorSearch));
            assert!(plan.operators.contains(&Operator::FullTextSearch));
            assert_eq!(plan.estimates.search_rows, 500);
            assert_eq!(plan.estimates.vector_rows, 500);
        }
        _ => unreachable!("unknown physical fixture"),
    }
}
