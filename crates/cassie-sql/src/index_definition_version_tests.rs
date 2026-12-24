use super::IndexMeta;
use crate::ast::{BinaryOp, CastIdentity, Expr, FunctionCall};
use crate::catalog::declarations::IndexKind;
use crate::definition_guard;
use crate::types::extended::TypedOperator;
use crate::types::DataType;
use std::collections::BTreeMap;

fn index(version: u32, expressions: &[&str], predicate: Option<&str>) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: version,
        collection: "t".to_owned(),
        name: "t_idx".to_owned(),
        field: "v".to_owned(),
        fields: vec!["v".to_owned()],
        expressions: expressions.iter().map(ToString::to_string).collect(),
        include_fields: Vec::new(),
        predicate: predicate.map(ToOwned::to_owned),
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    }
}

#[test]
fn should_tell_an_index_with_untrusted_keys_by_its_version() {
    // Arrange
    let column = r#"{"Column":"v"}"#;
    let cases = [
        (index(0, &[], None), false),
        (index(1, &[], None), false),
        (index(0, &[column], None), true),
        (index(1, &[], Some(column)), true),
        (index(2, &[column], Some(column)), false),
    ];

    for (index, outdated) in cases {
        // Act
        let result = index.is_outdated();

        // Assert
        assert_eq!(result, outdated, "{index:?}");
    }
}

#[test]
fn should_give_only_evaluated_indexes_the_version_that_earlier_readers_refuse() {
    // Arrange
    let plain = index(0, &[], None);
    let evaluated = index(0, &[r#"{"Column":"v"}"#], None);

    // Act
    let versions = [plain, evaluated].map(|index| index.current_definition_version());

    // Assert
    assert_eq!(versions, [1, IndexMeta::EVALUATED_VERSION]);
    assert!(versions
        .map(definition_guard::index_version)
        .iter()
        .all(Result::is_ok));
    assert!(definition_guard::version(IndexMeta::EVALUATED_VERSION).is_err());
    assert!(definition_guard::index_version(4).is_err());
}

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn call(name: &str, argument: Expr) -> Expr {
    Expr::Function(Box::new(FunctionCall {
        name: name.to_owned(),
        args: vec![argument],
        ..FunctionCall::default()
    }))
}

fn binary(op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(column("v")),
        op,
        right: Box::new(right),
    }
}

fn typed(operator: TypedOperator, right: Expr) -> Expr {
    binary(BinaryOp::Typed { operator }, right)
}

fn constant(data_type: DataType) -> Expr {
    Expr::Cast {
        expr: Box::new(Expr::StringLiteral("{}".to_owned())),
        data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

#[test]
fn should_give_the_latest_version_to_an_index_of_a_value_computed_otherwise_now() {
    // Arrange
    let numbers = DataType::Array(Box::new(DataType::Int));
    let cases = [
        (call("concat", column("v")), 3),
        (call("pg_catalog.CONCAT", column("v")), 3),
        (call("lower", call("concat", column("v"))), 3),
        (call("lower", column("concat")), 2),
        (binary(BinaryOp::Concat, column("w")), 3),
        (typed(TypedOperator::Concat, column("w")), 3),
        (binary(BinaryOp::ByteaConcat, column("w")), 2),
        (typed(TypedOperator::ContainsOrEqual, column("w")), 3),
        (
            typed(TypedOperator::ContainedOrEqual, constant(numbers.clone())),
            3,
        ),
        (typed(TypedOperator::Overlap, constant(numbers)), 3),
        (
            typed(TypedOperator::ContainsOrEqual, constant(DataType::Jsonb)),
            2,
        ),
        (
            binary(BinaryOp::Eq, Expr::StringLiteral("concat".to_owned())),
            2,
        ),
    ];

    for (expression, version) in cases {
        let stored = serde_json::to_string(&expression).expect("encode an expression");
        let keys = [stored.as_str()];

        // Act
        let current = [index(0, &keys, None), index(0, &[], Some(stored.as_str()))]
            .map(|index| index.current_definition_version());
        let outdated = [1, 2, 3].map(|old| index(old, &keys, None).is_outdated());

        // Assert
        assert_eq!(current, [version; 2], "{stored}");
        assert_eq!(outdated, [true, version == 3, false], "{stored}");
        assert!(definition_guard::index_version(version).is_ok());
    }
}
