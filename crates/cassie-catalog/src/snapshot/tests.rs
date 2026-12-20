use std::cell::Cell;
use std::collections::HashMap;

use cassie_core::request::accounted::AccountingError;
use cassie_vector::types::{DistanceMetric, HnswGraphNode, HnswGraphState};

use super::{
    name_may_belong_to, sequence_definition_exact_eq, ExactMetadataEq, HeapBytes, SnapshotControls,
    SnapshotReservation,
};

#[derive(Debug, PartialEq, Eq)]
enum TestError {
    Interrupted,
    Accounting,
}

impl From<AccountingError> for TestError {
    fn from(_: AccountingError) -> Self {
        Self::Accounting
    }
}

struct TestControls {
    interrupt_on_check: Option<usize>,
    checks: Cell<usize>,
}

impl TestControls {
    fn running() -> Self {
        Self {
            interrupt_on_check: None,
            checks: Cell::new(0),
        }
    }

    fn interrupt_on(check: usize) -> Self {
        Self {
            interrupt_on_check: Some(check),
            checks: Cell::new(0),
        }
    }
}

/// Lease that admits every request, since these tests do not measure query memory.
struct TestReservation;

impl SnapshotReservation for TestReservation {
    type Error = TestError;

    fn try_grow(&mut self, _additional_bytes: usize) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl SnapshotControls for TestControls {
    type Error = TestError;
    type ExpressionAttachment = ();
    type Reservation = TestReservation;

    fn reserve(&self, _bytes: usize) -> Result<Self::Reservation, Self::Error> {
        Ok(TestReservation)
    }

    fn snapshot_layout_overflow(&self) -> Self::Error {
        TestError::Accounting
    }

    // Name parsing is not exercised by these heap and equality tests, so no name is admitted.
    fn parse_name_parts(
        &self,
        _raw: &str,
    ) -> Result<Option<cassie_core::catalog::controlled_name::Parts>, Self::Error> {
        Ok(None)
    }

    fn check_interruption(&self) -> Result<(), Self::Error> {
        let check = self.checks.get();
        self.checks.set(check.saturating_add(1));
        if self.interrupt_on_check == Some(check) {
            Err(TestError::Interrupted)
        } else {
            Ok(())
        }
    }

    fn expression_clone_bytes(
        &self,
        _expression: &cassie_sql::ast::Expr,
    ) -> Result<usize, Self::Error> {
        self.check_interruption()?;
        Ok(0)
    }
}

fn graph(vector_capacity: usize) -> HnswGraphState {
    let mut vector = Vec::with_capacity(vector_capacity);
    vector.extend([1.0_f32, 2.0]);
    HnswGraphState {
        version: 1,
        source_fingerprint: 9,
        row_count: 1,
        dimensions: 2,
        metric: DistanceMetric::L2,
        entry_point: Some("node".to_owned()),
        max_layer: 0,
        nodes: vec![HnswGraphNode {
            id: "node".to_owned(),
            vector,
            magnitude: 3.0,
            layers: vec![vec!["neighbor".to_owned()]],
        }],
    }
}

#[test]
fn should_compare_metadata_without_container_capacity() {
    // Arrange
    let mut compact = HashMap::with_capacity(1);
    compact.insert("graph".to_owned(), graph(2));
    let mut expanded = HashMap::with_capacity(128);
    let mut expanded_key = String::with_capacity(128);
    expanded_key.push_str("graph");
    expanded.insert(expanded_key, graph(256));
    let controls = TestControls::running();

    // Act
    let equal = compact
        .exact_eq(&expanded, &controls)
        .expect("metadata comparison");

    // Assert
    assert!(equal);
}

#[test]
fn should_charge_growth_in_nested_vector_capacity() {
    // Arrange
    let compact = graph(2);
    let expanded = graph(256);
    let controls = TestControls::running();
    let compact_bytes = compact.heap_bytes(&controls).expect("compact size");
    let expanded_bytes = expanded.heap_bytes(&controls).expect("expanded size");
    let mut grown = graph(2);

    // Act
    grown.nodes[0].vector.push(3.0);
    let grown_bytes = grown.heap_bytes(&controls).expect("grown size");

    // Assert
    assert!(expanded_bytes > compact_bytes);
    assert!(grown_bytes > compact_bytes);
}

#[test]
fn should_stop_heap_walk_after_nested_interruption() {
    // Arrange
    let value = vec![String::from("retained")];
    let controls = TestControls::interrupt_on(1);

    // Act
    let result = value.heap_bytes(&controls);

    // Assert
    assert!(matches!(result, Err(TestError::Interrupted)));
}

#[test]
fn should_stop_text_identity_at_an_interruption_boundary() {
    // Arrange
    let left = "x".repeat(8_192);
    let right = left.clone();
    let controls = TestControls::interrupt_on(1);

    // Act
    let result = left.exact_eq(&right, &controls);

    // Assert
    assert!(matches!(result, Err(TestError::Interrupted)));
}

#[test]
fn should_compare_float_identity_by_its_exact_bits() {
    // Arrange
    let nan = f64::from_bits(0x7ff8_0000_0000_0011);
    let same_nan = f64::from_bits(0x7ff8_0000_0000_0011);
    let different_nan = f64::from_bits(0x7ff8_0000_0000_0012);
    let controls = TestControls::running();

    // Act
    let same = nan
        .exact_eq(&same_nan, &controls)
        .expect("same NaN payload");
    let different = nan
        .exact_eq(&different_nan, &controls)
        .expect("different NaN payload");
    let signed_zero = 0.0_f64.exact_eq(&-0.0, &controls).expect("signed zero");

    // Assert
    assert!(same);
    assert!(!different);
    assert!(!signed_zero);
}

#[test]
fn should_keep_quoted_unscoped_names_in_scope() {
    // Arrange
    let database = "Quoted.Database";
    let quoted_relation = r#""Quoted.Database"."Quoted.Schema"."Quoted.Table""#;
    let quoted_namespace = r#""Quoted.Database"."Quoted.Schema""#;
    let other_database = r#""Other.Database"."Quoted.Schema"."Quoted.Table""#;
    let unscoped_relation = "standalone_relation";
    let unscoped_namespace = "standalone_namespace";

    // Act
    let includes_quoted_relation = name_may_belong_to(quoted_relation, database, false);
    let includes_quoted_namespace = name_may_belong_to(quoted_namespace, database, true);
    let includes_other_database = name_may_belong_to(other_database, database, false);
    let includes_unscoped_relation = name_may_belong_to(unscoped_relation, database, false);
    let includes_unscoped_namespace = name_may_belong_to(unscoped_namespace, database, true);

    // Assert
    assert!(includes_quoted_relation);
    assert!(includes_quoted_namespace);
    assert!(!includes_other_database);
    assert!(includes_unscoped_relation);
    assert!(includes_unscoped_namespace);
}

#[test]
fn should_ignore_live_sequence_state_in_definition_equality() {
    // Arrange
    let definition = cassie_core::catalog::sequence::SequenceMeta::new(
        "public.orders_id_seq",
        cassie_core::types::DataType::BigInt,
    );
    let mut advanced = definition.clone();
    advanced.current_value = 48;
    advanced.is_called = true;
    let controls = TestControls::running();

    // Act
    let equal = sequence_definition_exact_eq(&definition, &advanced, &controls)
        .expect("compare unchanged sequence definition");

    // Assert
    assert!(equal);
}
