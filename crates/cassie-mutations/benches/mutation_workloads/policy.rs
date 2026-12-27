use std::collections::HashSet;

use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_core::catalog::declarations::IdentityGeneration;
use cassie_core::catalog::declarations::IdentityGeneration::{Always, ByDefault};
use cassie_core::types::{DataType, Value};
use cassie_mutations::insert_source::{insert_source_width, validate_insert_source_rows};
use cassie_mutations::write::equality::{collect_conjuncts, column_equality};
use cassie_mutations::write::returning_types::returning_data_types;
use cassie_mutations::{
    apply_identity_policy, decide_insert_conflict, ColumnGeneration, ConflictDecisionError,
    InsertConflictDecision, InsertValue,
};
use cassie_sql::ast::{
    Expr, InsertConflictAction, InsertOverriding, InsertStatement, QueryStatement,
};
use cassie_sql::parser::{parse_expression, parse_statement};
use serde_json::Value as Json;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct IdentityField {
    name: &'static str,
    identity: Option<IdentityGeneration>,
}

pub(super) const IDENTITY_FIELDS: [IdentityField; 3] = [
    IdentityField {
        name: "id",
        identity: Some(Always),
    },
    IdentityField {
        name: "version",
        identity: Some(ByDefault),
    },
    IdentityField {
        name: "value",
        identity: None,
    },
];

pub(super) fn identity_row(ordinal: i64, explicit: bool) -> Vec<InsertValue> {
    vec![
        if explicit {
            InsertValue::Value(Value::Int64(ordinal))
        } else {
            InsertValue::Default
        },
        InsertValue::Value(Value::Int64(ordinal + 1)),
        InsertValue::Value(Value::Int64(ordinal + 2)),
    ]
}

pub(super) fn apply_identity(
    overriding: Option<InsertOverriding>,
    rows: Vec<Vec<InsertValue>>,
) -> Result<
    (Vec<IdentityField>, Vec<Vec<InsertValue>>),
    cassie_core::catalog::sequence::SequenceError,
> {
    apply_identity_policy(
        overriding,
        IDENTITY_FIELDS.to_vec(),
        rows,
        |field| field.identity.map(ColumnGeneration::Identity),
        |field| field.name,
        |cell| matches!(cell, InsertValue::Default),
    )
}

pub(super) fn insert(sql: &str) -> InsertStatement<()> {
    let QueryStatement::Insert(insert) = parse_statement(sql).unwrap().statement else {
        panic!("INSERT fixture");
    };
    insert
}

pub(super) fn source_schema() -> CollectionSchema {
    CollectionSchema {
        collection: "source".to_owned(),
        fields: ["id", "version", "value"]
            .into_iter()
            .map(|name| FieldMeta::declared(name.to_owned(), DataType::Int, false, None))
            .collect(),
    }
}

pub(super) fn should_select_insert_source_width() {
    // Arrange
    let cases = [
        ("INSERT INTO target VALUES (1, 2), (3, 4)", 2),
        ("INSERT INTO target SELECT * FROM source", 3),
        ("INSERT INTO target SELECT version FROM source", 1),
    ];
    let schema = source_schema();
    // Act
    let widths = cases.map(|(sql, _)| insert_source_width(&insert(sql), &schema));
    // Assert
    assert_eq!(widths, cases.map(|(_, width)| width));
}

pub(super) fn should_report_the_first_wrong_source_width(rows: &[Vec<InsertValue>]) {
    // Arrange
    let mut malformed = rows.to_vec();
    malformed[1].truncate(2);
    malformed[2].truncate(1);
    // Act
    let actual = validate_insert_source_rows(&malformed, IDENTITY_FIELDS.len());
    // Assert
    assert_eq!(
        actual,
        Err("INSERT column/value counts mismatch: 3 columns, 2 values".into())
    );
}

pub(super) fn should_apply_declared_identity_overrides(rows: &[Vec<InsertValue>]) {
    // Arrange
    let expected: Vec<_> = rows.iter().map(|row| vec![row[2].clone()]).collect();
    let generated_default = vec![identity_row(12, false)];
    // Act
    let user = apply_identity(Some(InsertOverriding::User), rows.to_vec()).unwrap();
    let system = apply_identity(Some(InsertOverriding::System), rows.to_vec()).unwrap();
    let default = apply_identity(None, generated_default.clone()).unwrap();
    let error = apply_identity(None, rows.to_vec()).unwrap_err();
    // Assert
    assert_eq!(user, (vec![IDENTITY_FIELDS[2].clone()], expected));
    assert_eq!(system, (IDENTITY_FIELDS.to_vec(), rows.to_vec()));
    assert_eq!(default, (IDENTITY_FIELDS.to_vec(), generated_default));
    assert_eq!(error.sqlstate, "428C9");
    assert_eq!(
        error.message,
        "cannot insert a non-DEFAULT value into column \"id\""
    );
}

pub(super) struct ConflictCase {
    action: Option<InsertConflictAction<()>>,
    has_target: bool,
    conflict_row: Option<&'static str>,
    unique_error: bool,
    expected: Result<InsertConflictDecision<'static>, ConflictDecisionError>,
}

impl ConflictCase {
    pub(super) fn evaluate(
        &self,
        affected: &HashSet<String>,
    ) -> Result<InsertConflictDecision<'static>, ConflictDecisionError> {
        decide_insert_conflict(
            self.action.as_ref(),
            self.has_target,
            self.conflict_row,
            self.unique_error,
            affected,
        )
    }
}

pub(super) fn conflict_cases() -> [ConflictCase; 8] {
    use ConflictDecisionError::{CardinalityViolation, ConflictWithoutClause};
    use InsertConflictAction::DoNothing;
    use InsertConflictDecision::{Insert, PropagateUniqueViolation};
    let update = || InsertConflictAction::DoUpdate {
        assignments: Vec::new(),
        filter: None,
    };
    [
        (None, false, None, false, Ok(Insert)),
        (
            None,
            false,
            Some("fresh"),
            false,
            Err(ConflictWithoutClause),
        ),
        (
            Some(DoNothing),
            true,
            Some("fresh"),
            true,
            Ok(InsertConflictDecision::DoNothing),
        ),
        (
            Some(DoNothing),
            false,
            None,
            true,
            Ok(InsertConflictDecision::DoNothing),
        ),
        (
            Some(DoNothing),
            true,
            None,
            true,
            Ok(PropagateUniqueViolation),
        ),
        (
            Some(update()),
            true,
            Some("already"),
            false,
            Err(CardinalityViolation),
        ),
        (
            Some(update()),
            true,
            Some("fresh"),
            false,
            Ok(InsertConflictDecision::DoUpdate("fresh")),
        ),
        (
            Some(update()),
            true,
            None,
            true,
            Ok(PropagateUniqueViolation),
        ),
    ]
    .map(
        |(action, has_target, conflict_row, unique_error, expected)| ConflictCase {
            action,
            has_target,
            conflict_row,
            unique_error,
            expected,
        },
    )
}

pub(super) fn should_classify_each_conflict(cases: &[ConflictCase], affected: &HashSet<String>) {
    // Arrange
    let expected: Vec<_> = cases.iter().map(|case| case.expected).collect();
    // Act
    let actual: Vec<_> = cases.iter().map(|case| case.evaluate(affected)).collect();
    // Assert
    assert_eq!(actual, expected);
}

pub(super) fn keyed_candidates(expr: &Expr) -> Vec<(&str, Json)> {
    let mut leaves = Vec::new();
    collect_conjuncts(expr, &mut leaves);
    leaves
        .into_iter()
        .filter_map(|part| {
            column_equality(part, |literal| match literal {
                Expr::IntegerLiteral(value) => Some(Json::from(*value)),
                Expr::NumericLiteral(value) => value.parse::<i64>().ok().map(Json::from),
                Expr::StringLiteral(value) => Some(Json::String(value.clone())),
                Expr::Null => Some(Json::Null),
                _ => None,
            })
        })
        .collect()
}

pub(super) fn fixture_predicates() -> [Expr; 4] {
    [
        "id = 7 AND ('blue' = color AND missing = NULL)",
        "id = 7 OR color = 'blue'",
        "id = other AND 3 = version",
        "weight > 3 AND id = 11",
    ]
    .map(|sql| parse_expression(sql).expect("valid predicate fixture"))
}

pub(super) fn should_extract_ordered_non_null_equality_candidates(predicates: &[Expr; 4]) {
    // Arrange
    let expected = [
        vec![("id", Json::from(7)), ("color", Json::from("blue"))],
        Vec::new(),
        vec![("version", Json::from(3))],
        vec![("id", Json::from(11))],
    ];
    // Act
    let actual = predicates.each_ref().map(keyed_candidates);
    // Assert
    assert_eq!(actual, expected);
}

pub(super) fn returning(fields: &[super::payload::Field], names: &[&str]) -> Vec<DataType> {
    returning_data_types(
        names.iter().copied(),
        fields,
        |field| field.name.as_str(),
        |field| &field.data_type,
    )
}

pub(super) fn returning_names(width: usize) -> [String; 6] {
    [
        "id".to_owned(),
        "row.AMOUNT".to_owned(),
        "row.\"Quoted.Dot\"".to_owned(),
        "lanes".to_owned(),
        if width > 8 {
            format!("field_{:03}", width - 1)
        } else {
            "a\"b".to_owned()
        },
        "missing".to_owned(),
    ]
}

pub(super) fn should_resolve_exact_and_qualified_returning_types(
    fields: &[super::payload::Field],
    names: &[&str],
) {
    // Arrange
    let expected = [
        DataType::BigInt,
        DataType::BigInt,
        DataType::Text,
        DataType::Array(Box::new(DataType::BigInt)),
        if fields.len() > 8 {
            DataType::BigInt
        } else {
            DataType::Boolean
        },
        DataType::Null,
    ];
    // Act
    let actual = returning(fields, names);
    // Assert
    assert_eq!(actual, expected);
}
