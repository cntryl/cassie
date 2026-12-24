use super::IndexMeta;
use crate::catalog::declarations::IndexKind;
use crate::definition_guard;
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
    assert!(definition_guard::index_version(IndexMeta::EVALUATED_VERSION + 1).is_err());
}
