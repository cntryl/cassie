use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_ddl::constraint_lifecycle::{
    assign_composite_primary_key_name, constraint_index_drop_error, plan_constraint_drop,
    prune_constraint_metadata, unique_fields_without_constraints,
    validate_constraint_index_attachment,
};
use cassie_sql::catalog_declarations::{IndexKind, IndexMeta};
use cassie_sql::declarations::NotNullOwnership;

use super::{case, count, measure_observed};

type Constraint = cassie_sql::declarations::FieldConstraint<()>;
const TABLE: &str = r#"tenant.sales."Order Items""#;
const SOURCE_INDEX: &str = "prepared_unique";

#[derive(Clone, Copy)]
enum DropKind {
    Generated,
    Composite,
    WrongSuffix,
    SameSuffix,
}

struct DropFixture {
    constraints: Vec<Constraint>,
    target: String,
    kind: DropKind,
}

#[derive(Debug, PartialEq)]
struct DropOutcome {
    remaining: Vec<Constraint>,
    released: Vec<String>,
    indexes: Vec<String>,
}

impl DropFixture {
    fn new(width: usize, kind: DropKind) -> Self {
        let mut constraints = (0..width)
            .map(|position| {
                let mut field = Constraint::new(format!("field_{position:03}"));
                field.not_null = true;
                field.not_null_ownership = NotNullOwnership::Explicit;
                field.unique = position % 2 == 0;
                if position % 4 == 2 {
                    field.unique_name = Some(format!("named_{position:03}"));
                }
                field
            })
            .collect::<Vec<_>>();
        constraints[0].primary_key = true;
        constraints[0].primary_key_name = Some("existing_pk".into());
        constraints[0].unique = false;
        let target = match kind {
            DropKind::Generated => format!("Order Items_field_{:03}_key", width / 2),
            DropKind::Composite => {
                for (position, field) in constraints[..2].iter_mut().enumerate() {
                    field.primary_key = true;
                    field.primary_key_name = Some("existing_pk".into());
                    field.primary_key_ordinal = Some(u32::try_from(position).expect("key ordinal"));
                }
                constraints[0].not_null_ownership = NotNullOwnership::ExplicitAndPrimaryKey;
                constraints[1].not_null_ownership = NotNullOwnership::PrimaryKey;
                constraints[1].default_value = Some(serde_json::json!(7));
                "existing_pk".into()
            }
            DropKind::WrongSuffix => "missing_unrelated_suffix".into(),
            DropKind::SameSuffix => "Order Items_nonexistent_key".into(),
        };
        Self {
            constraints,
            target,
            kind,
        }
    }

    fn run(&self) -> Result<Option<DropOutcome>, String> {
        let plan = plan_constraint_drop(
            TABLE,
            self.constraints.clone(),
            black_box(&self.target),
            matches!(self.kind, DropKind::WrongSuffix),
        )?;
        Ok(plan.map(|mut plan| {
            let indexes = prune_constraint_metadata(
                TABLE,
                &mut plan.remaining_constraints,
                plan.dropped_index,
            );
            let released = unique_fields_without_constraints(
                &plan.remaining_constraints,
                plan.constrained_unique_fields,
            );
            DropOutcome {
                remaining: plan.remaining_constraints,
                released,
                indexes,
            }
        }))
    }

    /// Refs #2008
    fn should_distinguish_generated_and_explicit_names_by_case(&self) {
        // Arrange
        let mut constraints = self.constraints.clone();
        let mut sibling = Constraint::new("quoted_sibling");
        sibling.unique = true;
        sibling.unique_name = Some(self.target.to_ascii_lowercase());
        constraints.push(sibling.clone());

        // Act
        let ambiguous = plan_constraint_drop(
            TABLE,
            constraints.clone(),
            &self.target.to_ascii_uppercase(),
            true,
        );
        let exact = plan_constraint_drop(TABLE, constraints, &self.target, false);

        // Assert
        assert!(ambiguous.expect("ambiguous names are missing").is_none());
        let exact = exact
            .expect("exact name succeeds")
            .expect("matching constraint");
        assert_eq!(exact.constrained_unique_fields, ["field_008"]);
        assert_eq!(exact.remaining_constraints.last(), Some(&sibling));
    }

    fn should_preserve_other_declarations_and_exact_index_names(&self) -> usize {
        // Arrange
        let mut remaining = self.constraints.clone();
        let expected = match self.kind {
            DropKind::Generated => {
                let field = &mut remaining[self.constraints.len() / 2];
                field.unique = false;
                Ok(Some(DropOutcome {
                    released: vec![field.field.clone()],
                    indexes: vec![format!(r#""Order Items_{}_key""#, field.field)],
                    remaining,
                }))
            }
            DropKind::Composite => {
                for field in &mut remaining[..2] {
                    field.primary_key = false;
                    field.primary_key_name = None;
                    field.primary_key_ordinal = None;
                    field.not_null_ownership = NotNullOwnership::Explicit;
                }
                Ok(Some(DropOutcome {
                    released: vec!["field_000".into(), "field_001".into()],
                    indexes: vec!["existing_pk".into(), r#""Order Items_pkey""#.into()],
                    remaining,
                }))
            }
            DropKind::WrongSuffix => Ok(None),
            DropKind::SameSuffix => Err(format!(
                "constraint '{}' does not exist on collection '{TABLE}'",
                self.target
            )),
        };

        // Act
        let actual = self.run();

        // Assert
        assert_eq!(actual, expected);
        drop_cardinality(&actual)
    }
}

fn drop_cardinality(outcome: &Result<Option<DropOutcome>, String>) -> usize {
    outcome
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map_or(0, |plan| plan.released.len())
}

fn drops(runner: &mut CassieStressRunner) {
    for (scale, width, kind) in [
        ("16-generated-drop", 16, DropKind::Generated),
        ("128-generated-drop", 128, DropKind::Generated),
        ("128-composite-drop", 128, DropKind::Composite),
        ("128-wrong-suffix", 128, DropKind::WrongSuffix),
        ("128-same-suffix", 128, DropKind::SameSuffix),
    ] {
        let case = case(
            "ddl_constraint_drop_lifecycle",
            scale,
            width,
            OperationUnit::Workflow,
        )
        .parameter("owned_inputs", "cloned")
        .parameter(
            "if_exists",
            matches!(kind, DropKind::WrongSuffix).to_string(),
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = DropFixture::new(width, kind);
        if width == 16 && matches!(kind, DropKind::Generated) {
            fixture.should_distinguish_generated_and_explicit_names_by_case();
        }
        let cardinality = fixture.should_preserve_other_declarations_and_exact_index_names();
        measure_observed(runner, case, started, 32, cardinality, || {
            drop_cardinality(black_box(&fixture.run()))
        });
    }
}

#[derive(Clone, Copy)]
enum IndexKindCase {
    Eligible,
    LateExplicitKey,
    AlreadyAttached,
    Partial,
}

struct IndexFixture {
    existing: Vec<Constraint>,
    additions: Vec<Constraint>,
    index: IndexMeta,
    kind: IndexKindCase,
    key_width: usize,
}

type IndexOutcome = (
    Vec<Constraint>,
    Result<Option<String>, String>,
    Option<String>,
);

impl IndexFixture {
    fn new(width: usize, key_width: usize, kind: IndexKindCase) -> Self {
        let mut existing = (0..width)
            .map(|position| {
                let mut field = Constraint::new(format!("existing_{position}"));
                field.unique = true;
                field.unique_name = Some(format!("existing_idx_{position}"));
                field
            })
            .collect::<Vec<_>>();
        if matches!(kind, IndexKindCase::AlreadyAttached) {
            existing[width - 1].unique_name = Some(SOURCE_INDEX.to_owned());
        }
        let mut additions = Vec::with_capacity(key_width * 2);
        let fields: Vec<String> = (0..key_width).map(|i| format!("email_{i}")).collect();
        for (position, name) in fields.iter().enumerate() {
            let ordinal = Some(u32::try_from(position).expect("key ordinal"));
            let mut primary = Constraint::new(format!("key_{position}"));
            primary.primary_key = true;
            primary.primary_key_ordinal = ordinal;
            if position + 1 == key_width && matches!(kind, IndexKindCase::LateExplicitKey) {
                primary.primary_key_name = Some("explicit_primary".into());
            }
            let mut unique = Constraint::new(name);
            unique.unique = true;
            unique.unique_name = Some("email_unique".into());
            unique.unique_ordinal = ordinal;
            if position == 0 {
                unique.constraint_index_name = Some(SOURCE_INDEX.to_owned());
            }
            additions.extend([primary, unique]);
        }
        let index = IndexMeta {
            definition_semantics_version: 0,
            collection: TABLE.to_owned(),
            name: SOURCE_INDEX.to_owned(),
            field: fields[0].clone(),
            fields,
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: matches!(kind, IndexKindCase::Partial).then(|| "email_0 IS NOT NULL".into()),
            kind: IndexKind::Scalar,
            unique: true,
            options: BTreeMap::new(),
        };
        Self {
            existing,
            additions,
            index,
            kind,
            key_width,
        }
    }

    fn run(&self) -> IndexOutcome {
        let mut additions = self.additions.clone();
        assign_composite_primary_key_name(TABLE, &mut additions);
        let attachment = validate_constraint_index_attachment(
            TABLE,
            black_box(&self.existing),
            &mut additions,
            Some(black_box(&self.index)),
        );
        let backing_drop = if matches!(&attachment, Ok(Some(_))) {
            constraint_index_drop_error(TABLE, &additions, "email_unique")
        } else {
            None
        };
        (additions, attachment, backing_drop)
    }

    fn should_name_the_key_and_preserve_attachment_precedence(&self) -> usize {
        // Arrange
        let result = match self.kind {
            IndexKindCase::Eligible | IndexKindCase::LateExplicitKey => {
                Ok(Some(SOURCE_INDEX.into()))
            }
            IndexKindCase::AlreadyAttached => Err(format!(
                "index '{SOURCE_INDEX}' already backs a table constraint"
            )),
            IndexKindCase::Partial => Err(format!(
                "index '{SOURCE_INDEX}' cannot back a UNIQUE constraint"
            )),
        };
        let mut expected = self.additions.clone();
        for idx in 0..self.key_width {
            if !matches!(self.kind, IndexKindCase::LateExplicitKey) {
                expected[idx * 2].primary_key_name = Some("Order Items_pkey".into());
            }
            if result.is_ok() {
                expected[idx * 2 + 1].constraint_index_name = Some(SOURCE_INDEX.into());
            }
        }
        let expected_backing = result.is_ok().then(|| format!(
            "cannot drop index 'email_unique' because constraint 'email_unique' on '{TABLE}' requires it; drop the constraint instead"
        ));

        // Act
        let outcome = self.run();

        // Assert
        assert_eq!(outcome, (expected, result, expected_backing));
        index_cardinality(&outcome)
    }
}

fn index_cardinality(outcome: &IndexOutcome) -> usize {
    if outcome.1.is_ok() {
        outcome
            .0
            .iter()
            .filter(|field| field.constraint_index_name.is_some())
            .count()
    } else {
        0
    }
}

fn indexes(runner: &mut CassieStressRunner) {
    for (scale, width, key_width, kind) in [
        ("16-index-attach", 16, 2, IndexKindCase::Eligible),
        (
            "128-index-attach-late-key",
            128,
            8,
            IndexKindCase::LateExplicitKey,
        ),
        ("128-index-in-use", 128, 8, IndexKindCase::AlreadyAttached),
        ("128-index-partial", 128, 8, IndexKindCase::Partial),
    ] {
        let case = case(
            "ddl_constraint_index_lifecycle",
            scale,
            width,
            OperationUnit::Workflow,
        )
        .parameter("key_width", count(key_width).to_string())
        .parameter("owned_inputs", "cloned");
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = IndexFixture::new(width, key_width, kind);
        let cardinality = fixture.should_name_the_key_and_preserve_attachment_precedence();
        measure_observed(runner, case, started, 32, cardinality, || {
            index_cardinality(black_box(&fixture.run()))
        });
    }
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    drops(runner);
    indexes(runner);
}
