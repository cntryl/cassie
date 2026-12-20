use std::collections::BTreeMap;
use std::time::Instant;

use cassie_catalog::catalog::constraints::FieldConstraint;
use cassie_catalog::catalog::Catalog;
use cassie_core::types::DataType;
use cassie_mutations::write::referential_action::{referenced_row_message, ForeignKeyAction};
use cassie_mutations::write::referential_row_wait::ReferenceProof;
use cassie_mutations::write::truncate::{expand_truncated_tables, UnlistedReference};
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use cassie_runtime::CassieError;
use serde_json::{json, Value as Json};

pub(super) const ACTIONS: [Option<&str>; 8] = [
    Some("cascade"),
    Some("SET NULL"),
    Some("set default"),
    Some("Restrict"),
    Some("NO ACTION"),
    None,
    Some("no-op"),
    Some(" CASCADE"),
];

pub(super) fn should_resolve_foreign_key_actions() {
    // Arrange
    use ForeignKeyAction::{Cascade, NoAction, Restrict, SetDefault, SetNull};
    let expected = [
        Cascade, SetNull, SetDefault, Restrict, NoAction, NoAction, NoAction, NoAction,
    ];
    let default = json!({"target": 4});
    // Act
    let actual = ACTIONS.map(ForeignKeyAction::parse);
    let values = actual.map(|action| action.update_value(Some(&default)));
    let message = referenced_row_message("active_fk", "child", "parent", "id");
    // Assert
    assert_eq!(actual, expected);
    assert_eq!(
        values,
        std::array::from_fn(|index| if index == 2 {
            default.clone()
        } else {
            Json::Null
        })
    );
    assert_eq!(
        message,
        "foreign key constraint 'active_fk' on 'child' still references 'parent.id'"
    );
}

pub(super) struct TruncateFixture {
    names: Vec<String>,
    edges: BTreeMap<String, Vec<String>>,
}

impl TruncateFixture {
    pub(super) fn new(width: usize) -> Self {
        let names: Vec<_> = (0..width)
            .map(|index| format!("relation_{index:03}"))
            .collect();
        let edges = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let next = names[(index + 1) % width].clone();
                let same_parent = names[0].to_ascii_uppercase();
                (name.clone(), vec![next, same_parent])
            })
            .collect();
        Self { names, edges }
    }

    pub(super) fn expand(&self, cascade: bool) -> Result<Vec<String>, UnlistedReference> {
        expand_truncated_tables(&self.names[0..1], cascade, String::clone, |table| {
            self.edges.get(table).cloned().unwrap_or_default()
        })
    }

    pub(super) fn should_close_the_truncation_graph_in_dependency_order(&self) {
        // Arrange
        let missing = UnlistedReference {
            referencing: self.names[1].clone(),
            referenced: self.names[0].clone(),
        };
        // Act
        let cascade = self.expand(true);
        let restrict = self.expand(false);
        // Assert
        assert_eq!(cascade.as_deref(), Ok(self.names.as_slice()));
        assert_eq!(restrict, Err(missing));
    }
}

pub(super) fn proof_catalog(width: usize, changed: bool) -> Catalog {
    let catalog = Catalog::new();
    catalog.register_collection("parent", vec![("id".into(), DataType::BigInt)]);
    let mut parent = "parent".to_owned();
    for index in 1..width {
        let child = format!("child_{index:03}");
        let mut constraint = FieldConstraint::new("id");
        constraint.foreign_key_name = Some(format!("id_fk_{index:03}"));
        constraint.foreign_key_ordinal = Some(1);
        constraint.references_table = Some(parent);
        constraint.references_field = Some("id".to_owned());
        let delete_action = if changed && index == width - 1 {
            "RESTRICT"
        } else {
            "CASCADE"
        };
        constraint.foreign_key_on_delete = Some(delete_action.to_owned());
        constraint.foreign_key_on_update = Some("CASCADE".to_owned());
        catalog.register_collection_with_constraints(
            &child,
            vec![("id".into(), DataType::BigInt)],
            vec![constraint],
        );
        parent = child;
    }
    catalog
}

pub(super) fn capture(
    catalog: &Catalog,
    controls: &QueryExecutionControls,
) -> Result<ReferenceProof, CassieError> {
    ReferenceProof::capture(
        catalog,
        "parent",
        true,
        ["id"].into_iter(),
        |_| false,
        controls,
    )
}

pub(super) fn proof_controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

pub(super) fn should_validate_reference_proof_against_catalog_changes(
    original: &Catalog,
    changed: &Catalog,
) {
    // Arrange
    let controls = proof_controls();
    let exhausted = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: 1,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let cancel = QueryCancellationHandle::new();
    let canceled = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancel.clone(),
    );
    cancel.cancel();
    // Act
    let before = capture(original, &controls).unwrap();
    let same = capture(original, &controls).unwrap();
    let after = capture(changed, &controls).unwrap();
    let retained = controls.current_query_memory_bytes();
    let exhaustion = capture(original, &exhausted);
    let cancellation = capture(original, &canceled);
    let matched = before.still_valid(&same, false);
    let accepts_changed = before.still_valid(&after, false);
    drop((before, same, after));
    // Assert
    assert!(matched);
    assert!(!accepts_changed);
    assert!(retained > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert!(exhaustion.is_err());
    assert!(cancellation.is_err());
    assert_eq!(exhausted.current_query_memory_bytes(), 0);
    assert_eq!(canceled.current_query_memory_bytes(), 0);
}
