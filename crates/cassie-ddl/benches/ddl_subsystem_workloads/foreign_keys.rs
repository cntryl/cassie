use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_ddl::constraint_lifecycle::{
    clear_foreign_keys_on_column, foreign_keys_to_drop_for_target, referenced_column_dependency,
    referenced_table_dependency, referenced_unique_index_dependency, rewrite_referenced_field,
    rewrite_referenced_table, ConstraintRelation, ForeignKeyDependency,
};
use cassie_sql::declarations::FieldConstraint;

use super::{case, measure_observed};

const TABLE: &str = "tenant.sales.parent";
const OTHER_TABLE: &str = "tenant.sales.unrelated";
const ARCHIVE: &str = "tenant.archive.parent";
const KEY: &str = "id";

#[derive(Clone, Copy)]
enum Finding {
    Early,
    Late,
    Absent,
}

fn foreign_key(field: &str, name: &str, table: &str, column: &str) -> FieldConstraint {
    let mut value = FieldConstraint::new(field);
    value.foreign_key_name = Some(name.to_owned());
    value.references_table = Some(table.to_owned());
    value.references_field = Some(column.to_owned());
    value
}

fn dependency_fixture(tables: usize, finding: Finding) -> Vec<(String, Vec<FieldConstraint>)> {
    let mut all = Vec::with_capacity(tables);
    all.push((TABLE.into(), vec![foreign_key(KEY, "self_key", TABLE, KEY)]));
    for index in 1..tables {
        let table = format!("tenant.sales.t_{index:03}");
        let target = match finding {
            Finding::Early if index == 1 => TABLE,
            Finding::Late if index + 1 == tables => TABLE,
            _ => OTHER_TABLE,
        };
        all.push((
            table,
            vec![
                foreign_key("other", &format!("other_{index:03}"), OTHER_TABLE, KEY),
                foreign_key("parent_id", &format!("parent_{index:03}"), target, KEY),
            ],
        ));
    }
    all
}

fn relations(
    tables: &[(String, Vec<FieldConstraint>)],
) -> impl Iterator<Item = ConstraintRelation> + '_ {
    tables.iter().map(|(name, constraints)| ConstraintRelation {
        collection: name.clone(),
        constraints: constraints.clone(),
    })
}

fn should_deliver_only_the_first_external_dependency(
    fixture: &[(String, Vec<FieldConstraint>)],
    finding: Finding,
) -> usize {
    // Arrange
    let expected = match finding {
        Finding::Early => Some(1),
        Finding::Late => Some(fixture.len() - 1),
        Finding::Absent => None,
    };
    let count = std::cell::Cell::new(0);
    let input = relations(fixture).inspect(|_| count.set(count.get() + 1));

    // Act
    let table = referenced_table_dependency(TABLE, input);
    let column = referenced_column_dependency(TABLE, KEY, relations(fixture));

    // Assert
    let dependency = expected.map(|index| ForeignKeyDependency {
        collection: format!("tenant.sales.t_{index:03}"),
        constraint_name: format!("parent_{index:03}"),
    });
    assert_eq!(table, dependency);
    assert_eq!(column, dependency);
    assert_eq!(count.get(), expected.map_or(fixture.len(), |i| i + 1));
    usize::from(table.is_some())
}

fn dependencies(runner: &mut CassieStressRunner) {
    for (scale, tables, finding) in [
        ("16-fk-early", 16, Finding::Early),
        ("128-fk-late", 128, Finding::Late),
        ("128-fk-absent", 128, Finding::Absent),
    ] {
        let case = case(
            "ddl_foreign_key_dependency",
            scale,
            tables,
            OperationUnit::Lookup,
        )
        .parameter("owned_inputs", "cloned_on_demand");
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = dependency_fixture(tables, finding);
        let cardinality = should_deliver_only_the_first_external_dependency(&fixture, finding);
        measure_observed(runner, case, started, 32, cardinality, || {
            usize::from(
                black_box(referenced_table_dependency(
                    TABLE,
                    relations(black_box(&fixture)),
                ))
                .is_some(),
            )
        });
    }
}

struct CascadeFixture {
    tables: Vec<(String, Vec<FieldConstraint>)>,
    first_child: Vec<FieldConstraint>,
    index_fields: [String; 1],
}

struct CascadeOutcome {
    constraints: Vec<FieldConstraint>,
    dependent_names: Vec<(String, String)>,
    alternative: Option<ForeignKeyDependency>,
}

impl CascadeFixture {
    fn new(tables: usize) -> Self {
        let mut all = dependency_fixture(tables, Finding::Absent);
        all[0]
            .1
            .push(foreign_key("parent_id", "parent_self_other", TABLE, KEY));
        for (index, (_, constraints)) in all.iter_mut().enumerate().skip(1) {
            if index % 4 == 1 {
                constraints[1].references_table = Some(TABLE.into());
            }
        }
        let mut first_child = all[1].1.clone();
        first_child[1].default_value = Some(serde_json::json!(7));
        first_child.push(foreign_key("note_parent", "note_fk", TABLE, "note"));
        Self {
            tables: all,
            first_child,
            index_fields: [KEY.into()],
        }
    }

    fn run(&self) -> CascadeOutcome {
        let alternative = referenced_unique_index_dependency(
            TABLE,
            &self.index_fields,
            true,
            relations(&self.tables),
        );
        let dependent_names =
            foreign_keys_to_drop_for_target(TABLE, Some(KEY), relations(black_box(&self.tables)));
        let mut constraints = self.first_child.clone();
        rewrite_referenced_field(&mut constraints, TABLE, KEY, "next_id");
        rewrite_referenced_table(&mut constraints, TABLE, ARCHIVE);
        clear_foreign_keys_on_column("parent_id", &mut constraints);
        CascadeOutcome {
            constraints,
            dependent_names,
            alternative,
        }
    }

    fn should_keep_foreign_key_roles_and_unrelated_metadata(&self) -> usize {
        // Arrange
        let mut names = vec![(TABLE.into(), "parent_self_other".into())];
        names.extend((1..self.tables.len()).step_by(4).map(|index| {
            (
                format!("tenant.sales.t_{index:03}"),
                format!("parent_{index:03}"),
            )
        }));
        let mut cleared = FieldConstraint::new("parent_id");
        cleared.default_value = Some(serde_json::json!(7));
        let untouched = foreign_key("other", "other_001", OTHER_TABLE, KEY);
        let renamed = foreign_key("note_parent", "note_fk", ARCHIVE, "note");

        // Act
        let actual = self.run();
        let without_alternative = referenced_unique_index_dependency(
            TABLE,
            &self.index_fields,
            false,
            relations(&self.tables),
        );
        let mut before_clear = self.first_child.clone();
        assert!(rewrite_referenced_field(
            &mut before_clear,
            TABLE,
            KEY,
            "next_id"
        ));

        // Assert
        assert_eq!(actual.dependent_names, names);
        assert_eq!(actual.constraints, [untouched, cleared, renamed]);
        assert_eq!(actual.alternative, None);
        assert_eq!(
            without_alternative,
            Some(ForeignKeyDependency {
                collection: TABLE.into(),
                constraint_name: "self_key".into(),
            })
        );
        assert_eq!(before_clear[1].references_field.as_deref(), Some("next_id"));
        assert_eq!(before_clear[2].references_field.as_deref(), Some("note"));
        actual.dependent_names.len()
    }
}

fn cascade(runner: &mut CassieStressRunner) {
    const TABLES: usize = 128;
    let case = case(
        "ddl_foreign_key_cascade",
        "128-fk-cascade",
        TABLES,
        OperationUnit::Workflow,
    )
    .parameter("owned_inputs", "cloned_on_demand");
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let fixture = CascadeFixture::new(TABLES);
    let cardinality = fixture.should_keep_foreign_key_roles_and_unrelated_metadata();
    measure_observed(runner, case, started, 32, cardinality, || {
        black_box(fixture.run()).dependent_names.len()
    });
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    dependencies(runner);
    cascade(runner);
}
