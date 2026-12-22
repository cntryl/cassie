use std::collections::BTreeMap;

use cassie_core::catalog::declarations::IndexKind;
use cassie_sql::catalog_declarations::IndexMeta;

use super::{conditions, conditions_on_index, BinaryOp};

type Expr = super::Expr<()>;

fn compare(column: &str, op: BinaryOp, value: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column(column.to_owned())),
        op,
        right: Box::new(value),
    }
}

fn equals(column: &str, value: i64) -> Expr {
    compare(column, BinaryOp::Eq, Expr::IntegerLiteral(value))
}

fn is_null(column: &str) -> Expr {
    Expr::IsNull {
        expr: Box::new(Expr::Column(column.to_owned())),
        negated: false,
    }
}

fn join(op: &BinaryOp, parts: impl IntoIterator<Item = Expr>) -> Expr {
    parts
        .into_iter()
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: op.clone(),
            right: Box::new(right),
        })
        .expect("at least one part")
}

fn all(parts: impl IntoIterator<Item = Expr>) -> Expr {
    join(&BinaryOp::And, parts)
}

fn index(fields: &[&str], predicate: Option<&Expr>) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: "items".to_owned(),
        name: "items_index".to_owned(),
        field: fields.first().map_or_else(String::new, ToString::to_string),
        fields: fields.iter().map(ToString::to_string).collect(),
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: predicate.map(spelled),
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    }
}

fn spelled(expr: &Expr) -> String {
    serde_json::to_string(expr).expect("serializable expression")
}

fn usable(filter: &Expr, index: &IndexMeta) -> Option<Vec<String>> {
    conditions_on_index(&conditions(filter), index)
        .map(|usable| usable.into_iter().map(spelled).collect())
}

#[test]
fn should_split_a_filter_at_every_top_level_conjunction_in_order() {
    // Arrange
    let either = join(&BinaryOp::Or, [equals("c", 3), equals("d", 4)]);
    let filter = all([
        all([equals("a", 1), equals("b", 2)]),
        all([either.clone(), equals("e", 5)]),
    ]);

    // Act
    let split = conditions(&filter)
        .into_iter()
        .map(|condition| spelled(condition.expr));

    // Assert
    let expected = [equals("a", 1), equals("b", 2), either, equals("e", 5)];
    assert!(split.eq(expected.iter().map(spelled)));
}

#[test]
fn should_keep_only_comparisons_of_indexed_columns_with_constants() {
    // Arrange
    let wanted = [equals("a", 1), compare("b", BinaryOp::Gt, Expr::Param(0))];
    let filter = all([
        wanted[0].clone(),
        equals("other", 7),
        is_null("b"),
        compare("a", BinaryOp::Eq, Expr::Column("b".to_owned())),
        join(&BinaryOp::Or, [equals("a", 1), equals("a", 2)]),
        wanted[1].clone(),
    ]);

    // Act
    let usable = usable(&filter, &index(&["a", "b"], None));

    // Assert
    assert_eq!(usable, Some(wanted.iter().map(spelled).collect()));
}

#[test]
fn should_stop_after_the_first_key_without_an_equality() {
    // Arrange
    let keys = index(&["a", "b", "c"], None);
    let gap = all([equals("c", 3), equals("a", 1)]);
    let range = all([
        equals("c", 3),
        compare("b", BinaryOp::Lt, Expr::IntegerLiteral(9)),
        equals("a", 1),
    ]);
    let trailing = all([equals("b", 2), equals("c", 3)]);

    // Act
    let usable = [&gap, &range, &trailing].map(|filter| usable(filter, &keys));

    // Assert
    let bound = compare("b", BinaryOp::Lt, Expr::IntegerLiteral(9));
    assert_eq!(
        usable,
        [
            Some(vec![spelled(&equals("a", 1))]),
            Some(vec![spelled(&equals("a", 1)), spelled(&bound)]),
            Some(Vec::new()),
        ]
    );
}

#[test]
fn should_name_the_column_that_a_comparison_proves_not_null() {
    // Arrange
    let filter = all([equals("a", 1), is_null("b"), equals("c", 3)]);

    // Act
    let conditions = conditions(&filter);
    let compared = conditions
        .iter()
        .map(super::Condition::compared_column)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(compared, [Some("a"), None, Some("c")]);
}

#[test]
fn should_require_every_part_of_a_partial_index_predicate() {
    // Arrange
    let predicate = all([is_null("gone"), equals("kind", 2)]);
    let partial = index(&["a"], Some(&predicate));
    let implied = all([equals("kind", 2), equals("a", 1), is_null("gone")]);
    let open = all([equals("a", 1), is_null("gone")]);

    // Act
    let used = usable(&implied, &partial);
    let declined = usable(&open, &partial);

    // Assert
    assert_eq!(used, Some(vec![spelled(&equals("a", 1))]));
    assert_eq!(declined, None);
}
