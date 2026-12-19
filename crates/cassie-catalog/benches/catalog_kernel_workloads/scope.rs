use cassie_bench_support::stress::CassieStressRunner;
use cassie_catalog::{normalize_search_path, LookupScope};

use super::{lookup, measure, measure_checked, operation, text_evidence};

struct Path {
    database: String,
    schemas: Vec<String>,
    enforce_database_scope: bool,
}

impl Path {
    fn new(index: usize, names: &[&str]) -> Self {
        Self {
            database: format!("catalog_db_{index}"),
            schemas: names.iter().map(ToString::to_string).collect(),
            enforce_database_scope: index.is_multiple_of(2),
        }
    }

    fn scope(&self) -> LookupScope<'_> {
        LookupScope {
            database: &self.database,
            search_path: &self.schemas,
            enforce_database_scope: self.enforce_database_scope,
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    order_cases(runner);
    measure_checked(
        runner,
        lookup("catalog_scope_current"),
        128,
        || {
            (
                (),
                std::array::from_fn(|i| {
                    let expected = [
                        "alpha", "beta", "gamma", "delta", "public", "west", "east", "public",
                    ][i];
                    let path = if i == 7 {
                        Path::new(i, &[])
                    } else {
                        Path::new(i, &[expected, "fallback"])
                    };
                    (path, expected)
                }),
            )
        },
        |(), (path, expected)| assert_eq!(path.scope().current_schema(), *expected),
        |(), (path, _)| text_evidence(path.scope().current_schema()),
    );

    measure(
        runner,
        operation("catalog_normalize_search_path").parameter("input_ownership", "cloned"),
        64,
        || {
            (
                (),
                [
                    (
                        Path::new(0, &["  app ", "", "  public"]),
                        &["app", "public"][..],
                    ),
                    (Path::new(1, &["   ", "\t"]), &["public"][..]),
                    (
                        Path::new(2, &["Sales", " Sales ", "pg_catalog"]),
                        &["Sales", "Sales", "pg_catalog"][..],
                    ),
                    (
                        Path::new(3, &["\u{2003}apac\u{2003}", " ops "]),
                        &["apac", "ops"][..],
                    ),
                    (Path::new(4, &[]), &["public"][..]),
                    (Path::new(5, &["x", "y", "z"]), &["x", "y", "z"][..]),
                    (Path::new(6, &["\t , ", "first\t"]), &[",", "first"][..]),
                    (
                        Path::new(7, &[" PG_Catalog ", "app", "app "]),
                        &["PG_Catalog", "app", "app"][..],
                    ),
                ],
            )
        },
        |(), (path, _)| normalize_search_path(path.schemas.clone()),
        |(), (_, expected), normalized| assert_eq!(normalized, *expected),
        |normalized| normalized.iter().map(|name| text_evidence(name)).sum(),
    );
}

fn order_cases(runner: &mut CassieStressRunner) {
    let first = [
        "alpha", "beta", "gamma", "delta", "east", "west", "app", "public",
    ];
    let catalog_names = [
        "pg_catalog",
        "PG_CATALOG",
        "pg_catalog",
        "Pg_Catalog",
        "pg_catalog",
        "PG_Catalog",
        "pg_catalog",
        "PG_CATALOG",
    ];
    for workload in [
        "catalog_scope_implicit",
        "catalog_scope_explicit",
        "catalog_scope_empty",
    ] {
        measure_checked(
            runner,
            lookup(workload),
            64,
            || {
                (
                    (),
                    std::array::from_fn(|i| {
                        let (names, expected) = match workload {
                            "catalog_scope_implicit" => {
                                (vec![first[i], "tail"], vec!["pg_catalog", first[i], "tail"])
                            }
                            "catalog_scope_explicit" => (
                                vec![first[i], catalog_names[i], first[i]],
                                vec![first[i], catalog_names[i], first[i]],
                            ),
                            _ => (Vec::new(), vec!["pg_catalog"]),
                        };
                        (Path::new(i, &names), expected)
                    }),
                )
            },
            |(), (path, expected)| should_preserve_the_fixture_search_order(path, expected),
            |(), (path, _)| {
                let order = path.scope().relation_search_order();
                order.iter().map(|name| text_evidence(name)).sum()
            },
        );
    }
}

fn should_preserve_the_fixture_search_order(path: &Path, expected: &[&str]) {
    // Arrange
    let scope = path.scope();
    // Act
    let order = scope.relation_search_order();
    // Assert
    assert_eq!(order, expected);
}
