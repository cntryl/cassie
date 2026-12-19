use std::collections::{BTreeSet, HashMap};
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_ddl::enum_view_text::quote_identifier;
use cassie_ddl::lifecycle::composite_field_rename::{rename_field_selections, FieldRename};
use cassie_ddl::lifecycle::schema_object_names::rewrite_relation_name_from_map;
use cassie_ddl::lifecycle::schema_qualifier_rewrite::rewrite_schema_qualifiers;

use super::{case, measure_observed};

const OLD_SCHEMA: &str = "old";
const NEW_SCHEMA: &str = "New Scope";

struct SchemaView {
    original: String,
    expected: String,
    before_name: String,
    next_name: String,
    parsed_relations: Option<BTreeSet<Vec<String>>>,
}

struct SchemaFixture {
    views: Vec<SchemaView>,
    relation_renames: HashMap<String, String>,
}

impl SchemaFixture {
    fn new(views: usize, scoped: bool) -> Self {
        let views = (0..views)
            .map(|i| {
                let original = format!(
                    "SELECT old.detail, src.detail, 'old.inventory_{i:03}' AS example \
                     FROM \"old\".inventory_{i:03} AS src \
                     JOIN public.options_{i:03} AS old ON src.id = old.id /* old.inventory_{i:03} */"
                );
                let alias = if scoped { "old" } else { "\"New Scope\"" };
                let expected = format!(
                        "SELECT {alias}.detail, src.detail, 'old.inventory_{i:03}' AS example \
                         FROM \"New Scope\".inventory_{i:03} AS src \
                         JOIN public.options_{i:03} AS old ON src.id = {alias}.id /* old.inventory_{i:03} */"
                );
                let before_name = format!("tenant.old.view_{i:03}");
                let next_name = if i % 2 == 0 {
                    format!("tenant.\"New Scope\".explicit_{i:03}")
                } else {
                    format!("tenant.\"New Scope\".view_{i:03}")
                };
                SchemaView {
                    original,
                    expected,
                    before_name,
                    next_name,
                    parsed_relations: scoped.then(|| BTreeSet::from([
                        vec![OLD_SCHEMA.to_owned(), format!("inventory_{i:03}")],
                        vec!["public".to_owned(), format!("options_{i:03}")],
                    ])),
                }
            })
            .collect::<Vec<_>>();
        let relation_renames = views
            .iter()
            .step_by(2)
            .map(|view| (view.before_name.clone(), view.next_name.clone()))
            .collect();
        Self {
            views,
            relation_renames,
        }
    }

    fn run(&self, view: &SchemaView) -> (String, String) {
        let query = rewrite_schema_qualifiers(
            black_box(&view.original),
            OLD_SCHEMA,
            NEW_SCHEMA,
            view.parsed_relations.as_ref(),
            &quote_identifier,
        );
        let name = rewrite_relation_name_from_map(
            &view.before_name,
            &self.relation_renames,
            "tenant.old",
            r#"tenant."New Scope""#,
        );
        (name, query)
    }

    fn should_rewrite_only_the_declared_schema_and_canonical_names(
        &self,
        syntax_valid: bool,
    ) -> usize {
        // Arrange
        let mut changed = 0;
        for view in &self.views {
            if syntax_valid {
                cassie_sql::parse_statement(&view.original).expect("fixture SELECT parses");
                cassie_sql::parse_statement(&view.expected).expect("renamed SELECT parses");
            }
            // Act
            let (name, query) = self.run(view);
            // Assert
            assert_eq!(name, view.next_name);
            assert_eq!(query, view.expected);
            changed += usize::from(name != view.before_name || query != view.original);
        }
        changed
    }
}

fn schemas(runner: &mut CassieStressRunner) {
    for (scale, views, scoped) in [
        ("8-bound-schema-views", 8, true),
        ("64-bound-schema-views", 64, true),
        ("64-schema-fallback-views", 64, false),
    ] {
        let case = case(
            "ddl_schema_rewrite_batch",
            scale,
            views,
            OperationUnit::Batch,
        )
        .parameter("parsed_relation_prefixes", scoped.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = SchemaFixture::new(views, scoped);
        let cardinality =
            fixture.should_rewrite_only_the_declared_schema_and_canonical_names(scoped);
        measure_observed(runner, case, started, 8, cardinality, || {
            fixture
                .views
                .iter()
                .filter(|view| {
                    let (name, query) = black_box(fixture.run(view));
                    name != view.before_name || query != view.original
                })
                .count()
        });
    }
}

struct CompositeView {
    original: String,
    expected: String,
    ambiguous: bool,
}

fn composite_fixture(views: usize, include_ambiguity: bool) -> Vec<CompositeView> {
    (0..views).map(|index| {
        let ambiguous = include_ambiguity && index % 4 == 0;
        let other = if ambiguous { "nested.status" } else { "o.status" };
        CompositeView {
            original: format!(
                "SELECT (o.payload).status, (o.payload).status AS named, {other}, '.status' AS example \
                 FROM orders_{index:03} AS o"
            ),
            expected: format!(
                "SELECT (o.payload).\"Current Status\" AS status, (o.payload).\"Current Status\" AS named, \
                 {other}, '.status' AS example FROM orders_{index:03} AS o"
            ),
            ambiguous,
        }
    }).collect()
}

fn composite_rewrite(view: &CompositeView, qualifiers: &BTreeSet<String>) -> FieldRename {
    rename_field_selections(
        black_box(&view.original),
        "status",
        "Current Status",
        qualifiers,
        &quote_identifier,
    )
}

fn should_keep_composite_output_aliases_and_report_ambiguity(
    views: &[CompositeView],
    qualifiers: &BTreeSet<String>,
) -> usize {
    // Arrange
    let mut count = 0;
    for view in views {
        // Act
        let actual = composite_rewrite(view, qualifiers);
        // Assert
        assert_eq!(actual.query.as_deref(), Some(view.expected.as_str()));
        assert_eq!(actual.ambiguous, view.ambiguous);
        count += usize::from(actual.query.is_some());
    }
    count
}

fn composites(runner: &mut CassieStressRunner) {
    for (scale, views, ambiguity) in [
        ("8-composite-views", 8, false),
        ("64-composite-views-with-ambiguity", 64, true),
    ] {
        let case = case(
            "ddl_composite_view_rewrite",
            scale,
            views,
            OperationUnit::Batch,
        )
        .parameter(
            "ambiguous_views",
            if ambiguity { views / 4 } else { 0 }.to_string(),
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = composite_fixture(views, ambiguity);
        let qualifiers = BTreeSet::from(["o".to_owned()]);
        let cardinality =
            should_keep_composite_output_aliases_and_report_ambiguity(&fixture, &qualifiers);
        measure_observed(runner, case, started, 8, cardinality, || {
            fixture
                .iter()
                .filter(|view| {
                    black_box(composite_rewrite(view, &qualifiers))
                        .query
                        .is_some()
                })
                .count()
        });
    }
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    schemas(runner);
    composites(runner);
}
