use super::{contains_session_constant, fix_session_constants};
use crate::sql::ast::{BinaryOp, CastIdentity, Expr};
use crate::types::extended::temporal::zone::Zone;
use crate::types::extended::temporal::TemporalSession;
use crate::types::extended::ExtendedType;
use crate::types::DataType;

const INSTANT: DataType = DataType::Extended(ExtendedType::TimestampTz { precision: None });

fn constant(text: &str, data_type: DataType) -> Expr {
    Expr::Cast {
        expr: Box::new(Expr::StringLiteral(text.to_owned())),
        data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

fn since(constant: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column("at".to_owned())),
        op: BinaryOp::Gte,
        right: Box::new(constant),
    }
}

fn berlin() -> TemporalSession {
    TemporalSession {
        zone: Zone::from_bundled_iana("Europe/Berlin").expect("a zone"),
        ..TemporalSession::default()
    }
}

/// Every column is a `timestamptz`.
fn type_of(expression: &Expr) -> Option<DataType> {
    matches!(expression, Expr::Column(_)).then_some(INSTANT)
}

fn text(expression: &Expr) -> String {
    serde_json::to_string(expression).expect("an expression")
}

#[test]
fn should_fix_a_constant_to_the_instant_that_the_session_reads() {
    // Arrange
    let midnight = "2023-12-31 23:00:00+00";
    let cases = [
        (
            since(constant("2024-01-01", INSTANT)),
            since(Expr::StringLiteral(midnight.to_owned())),
        ),
        (
            since(constant("2024-01-01 00:00Z", INSTANT)),
            since(constant("2024-01-01 00:00Z", INSTANT)),
        ),
        (constant("2024-01-01", INSTANT), constant(midnight, INSTANT)),
    ];

    for (expression, expected) in cases {
        // Act
        let fixed = fix_session_constants(&expression, &berlin(), &type_of);

        // Assert
        let fixed = fixed.expect("a constant that the session can read");
        assert_eq!(text(&fixed), text(&expected));
        assert!(!contains_session_constant(&fixed));
    }
}

#[test]
fn should_keep_the_type_of_a_constant_that_is_compared_with_another_type() {
    // Arrange
    let session = TemporalSession {
        date_order: crate::types::extended::temporal::session::DateOrder::Dmy,
        ..TemporalSession::default()
    };
    let expression = since(constant("05/01/2026", DataType::Date));

    // Act
    let fixed = fix_session_constants(&expression, &session, &type_of).expect("a date");

    // Assert
    let expected = since(constant("2026-01-05", DataType::Date));
    assert_eq!(text(&fixed), text(&expected));
}

#[test]
fn should_fix_every_element_of_an_array_constant() {
    // Arrange
    let instants = DataType::Array(Box::new(INSTANT));
    let expression = constant("{2024-01-01,NULL}", instants);

    // Act
    let fixed = fix_session_constants(&expression, &berlin(), &type_of).expect("an array");

    // Assert
    assert!(contains_session_constant(&expression));
    assert!(!contains_session_constant(&fixed));
    assert!(text(&fixed).contains("2023-12-31 23:00:00+00"));
}

#[test]
fn should_not_fix_a_constant_that_the_session_cannot_read() {
    // Arrange
    let expression = since(constant("28/02/2026", DataType::Date));

    // Act
    let fixed = fix_session_constants(&expression, &TemporalSession::default(), &type_of);

    // Assert
    assert!(fixed.is_none());
}
