use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::catalog::domain_type::{DomainTypeMeta, DOMAIN_TYPE_FORMAT_VERSION};
use cassie_core::types::enum_type::{EnumMember, EnumRef, EnumType};
use cassie_core::types::{DataType, DomainCheck};
use cassie_ddl::domain_view_text::rewrite_cast_targets;
use cassie_ddl::enum_view_text::{
    followed_by_cast_to, quote_literal, replace_ranges, tokens, TokenKind,
};
use cassie_ddl::lifecycle::domain_constraints::{drop_constraint, rename_constraint};
use cassie_ddl::lifecycle::enum_descriptor_reference::mentions_enum;
use cassie_ddl::lifecycle::enum_labels::validate_labels;

use super::{case, measure_observed};

fn domain_fixture(len: usize) -> DomainTypeMeta {
    DomainTypeMeta {
        format_version: DOMAIN_TYPE_FORMAT_VERSION,
        database: "tenant".into(),
        name: "tenant.sales.amount".into(),
        object_id: 20,
        array_object_id: 21,
        owner_oid: 10,
        revision: 3,
        base: DataType::Int,
        not_null: true,
        default: None,
        checks: (0..len)
            .map(|index| DomainCheck {
                name: format!("check_{index:03}"),
                sql: format!("VALUE > -{}", index + 1),
                validated: index % 2 == 0,
            })
            .collect(),
    }
}

fn edit_domain(fixture: &DomainTypeMeta, rename: &str, drop: &str) -> DomainTypeMeta {
    let mut updated = black_box(fixture).clone();
    rename_constraint(&mut updated, rename, "renamed_range").expect("declared constraint rename");
    assert!(drop_constraint(&mut updated, drop, false).expect("declared constraint drop"));
    updated
}

fn should_preserve_domain_identity_and_the_remaining_checks(
    fixture: &DomainTypeMeta,
    width: usize,
) -> (String, String) {
    // Arrange
    let rename = format!("check_{:03}", width - 1);
    let drop = format!("check_{:03}", width / 2);
    let mut expected = fixture.clone();
    expected.checks[width - 1].name = "renamed_range".into();
    expected.checks.remove(width / 2);
    let mut refused = fixture.clone();

    // Act
    let changed = edit_domain(fixture, &rename, &drop);
    let duplicate = rename_constraint(&mut refused, &rename, &drop);
    let missing = drop_constraint(&mut refused, "absent", false);
    let ignored = drop_constraint(&mut refused, "absent", true);

    // Assert
    assert_eq!(changed, expected);
    assert_eq!(duplicate.expect_err("duplicate name").sql_state(), "42710");
    assert_eq!(missing.expect_err("absent name").sql_state(), "42704");
    assert!(!ignored.expect("if exists ignores absent name"));
    assert_eq!(&refused, fixture);
    (rename, drop)
}

fn domain_constraints(runner: &mut CassieStressRunner) {
    for (scale, width) in [("8-domain-checks", 8), ("64-domain-checks", 64)] {
        let case = case(
            "ddl_domain_constraint_lifecycle",
            scale,
            width,
            OperationUnit::Workflow,
        )
        .parameter("owned_inputs", "cloned")
        .parameter("commands_per_workflow", "2");
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = domain_fixture(width);
        let (rename, drop) =
            should_preserve_domain_identity_and_the_remaining_checks(&fixture, width);
        measure_observed(runner, case, started, 32, width - 1, || {
            black_box(edit_domain(&fixture, &rename, &drop))
                .checks
                .len()
        });
    }
}

struct DomainView {
    original: String,
    expected: String,
}

fn domain_views_fixture(views: usize) -> Vec<DomainView> {
    (0..views)
        .map(|index| DomainView {
            original: format!(
                "SELECT CAST(v AS sales.amount) AS total, v::sales.amount AS v2, \
             v::integer AS untouched, 'v::sales.amount' AS example FROM t_{index:03}"
            ),
            expected: format!(
                "SELECT CAST(v AS sales.\"New Amount\") AS total, v::sales.\"New Amount\" AS v2, \
             v::integer AS untouched, 'v::sales.amount' AS example FROM t_{index:03}"
            ),
        })
        .collect()
}

fn rewrite_domain_view(view: &DomainView) -> Option<String> {
    rewrite_cast_targets(black_box(&view.original), &|name| {
        (name == "sales.amount").then(|| "sales.\"New Amount\"".to_owned())
    })
}

fn should_rewrite_both_cast_forms_and_leave_other_types(views: &[DomainView]) {
    // Arrange
    for view in views {
        // Act
        let rewritten = rewrite_domain_view(view);
        // Assert
        assert_eq!(rewritten.as_deref(), Some(view.expected.as_str()));
    }
}

fn domain_views(runner: &mut CassieStressRunner) {
    const VIEWS: usize = 32;
    let case = case(
        "ddl_domain_view_rewrite",
        "32-domain-cast-views",
        VIEWS,
        OperationUnit::Batch,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let fixture = domain_views_fixture(VIEWS);
    should_rewrite_both_cast_forms_and_leave_other_types(&fixture);
    measure_observed(runner, case, started, 8, VIEWS, || {
        fixture
            .iter()
            .filter(|view| black_box(rewrite_domain_view(view)).is_some())
            .count()
    });
}

fn enum_labels(runner: &mut CassieStressRunner) {
    for (scale, labels, duplicate) in [
        ("16-enum-labels", 16, false),
        ("128-enum-labels", 128, false),
        ("128-enum-late-duplicate", 128, true),
    ] {
        let case = case(
            "ddl_enum_label_validation",
            scale,
            labels,
            OperationUnit::Operation,
        )
        .parameter("late_duplicate", duplicate.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let mut fixture = (0..labels)
            .map(|index| format!("status_ß_{index:03}"))
            .collect::<Vec<_>>();
        if duplicate {
            let (previous_labels, last_label) = fixture.split_at_mut(labels - 1);
            last_label[0].clone_from(&previous_labels[labels - 2]);
        }
        should_preserve_enum_label_validation_order(&fixture, duplicate);
        measure_observed(
            runner,
            case,
            started,
            32,
            if duplicate { 0 } else { labels },
            || {
                if black_box(validate_labels(black_box(&fixture))).is_ok() {
                    fixture.len()
                } else {
                    0
                }
            },
        );
    }
}

fn should_preserve_enum_label_validation_order(labels: &[String], duplicate: bool) {
    // Arrange
    let mut invalid = labels.to_vec();
    invalid.push("é".repeat(32));
    // Act
    let oversize = validate_labels(&invalid);
    let result = validate_labels(labels);
    // Assert
    assert_eq!(
        oversize
            .expect_err("64 bytes fails before duplicates")
            .sql_state(),
        "42602"
    );
    if duplicate {
        assert_eq!(
            result
                .expect_err("last label duplicates its neighbor")
                .sql_state(),
            "23505"
        );
    } else {
        result.expect("valid distinct labels");
    }
}

const MOOD_OID: u32 = 17_120;

struct EnumView {
    query: String,
    statement: serde_json::Value,
    expected: Option<String>,
}

fn enum_view_fixture(views: usize) -> Vec<EnumView> {
    let descriptor = EnumRef::new(EnumType {
        oid: MOOD_OID,
        array_oid: MOOD_OID + 1,
        qualified_name: "tenant.sales.mood".into(),
        name: "mood".into(),
        revision: 1,
        members: vec![EnumMember {
            member_id: 17_123,
            label: "draft".into(),
            sort_order: 1.0,
            uncommitted: false,
        }],
    });
    cassie_sql::with_enum_scope(
        Rc::new(move |name| (name == "mood").then(|| descriptor.clone())),
        || {
            (0..views)
                .map(|index| {
                    let (projection, rewritten) = match index % 3 {
                        0 => ("'draft'::mood", Some("'buyer''s draft'::mood")),
                        1 => (
                            "CAST('draft' AS mood)",
                            Some("CAST('buyer''s draft' AS mood)"),
                        ),
                        _ => ("'draft'", None),
                    };
                    let query =
                        format!("SELECT {projection} AS status, 'draft' AS note, {index} AS salt");
                    let parsed =
                        cassie_sql::parse_statement(&query).expect("valid enum view definition");
                    EnumView {
                        query,
                        statement: serde_json::to_value(parsed.statement)
                            .expect("serialize resolved enum descriptor"),
                        expected: rewritten.map(|projection| {
                            format!(
                                "SELECT {projection} AS status, 'draft' AS note, {index} AS salt"
                            )
                        }),
                    }
                })
                .collect()
        },
    )
}

fn rewrite_enum_view(view: &EnumView) -> Option<String> {
    if !mentions_enum(black_box(&view.statement), MOOD_OID) {
        return None;
    }
    let found = tokens(&view.query);
    let replacements = found
        .iter()
        .enumerate()
        .filter(|(index, token)| {
            token.kind == TokenKind::Literal
                && token.text == "draft"
                && followed_by_cast_to(&view.query, &found, *index, "mood")
        })
        .map(|(_, token)| (token.start, token.end, quote_literal("buyer's draft")))
        .collect::<Vec<_>>();
    (!replacements.is_empty()).then(|| replace_ranges(&view.query, &replacements))
}

fn should_rewrite_only_the_resolved_enum_casts(views: &[EnumView]) -> usize {
    // Arrange
    let mut expected_count = 0;
    for view in views {
        // Act
        let rewritten = rewrite_enum_view(view);
        // Assert
        assert_eq!(
            mentions_enum(&view.statement, MOOD_OID),
            view.expected.is_some()
        );
        assert!(!mentions_enum(&view.statement, MOOD_OID + 1));
        assert_eq!(rewritten, view.expected);
        expected_count += usize::from(view.expected.is_some());
    }
    expected_count
}

fn enum_views(runner: &mut CassieStressRunner) {
    const VIEWS: usize = 32;
    let case = case(
        "ddl_enum_view_rewrite",
        "32-enum-cast-views",
        VIEWS,
        OperationUnit::Batch,
    )
    .parameter("bind_shape", "parser_resolved_enum")
    .parameter("label_roles", "explicit_casts");
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let fixture = enum_view_fixture(VIEWS);
    let cardinality = should_rewrite_only_the_resolved_enum_casts(&fixture);
    measure_observed(runner, case, started, 8, cardinality, || {
        fixture
            .iter()
            .filter(|view| black_box(rewrite_enum_view(view)).is_some())
            .count()
    });
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    domain_constraints(runner);
    domain_views(runner);
    enum_labels(runner);
    enum_views(runner);
}
