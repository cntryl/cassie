use std::collections::BTreeMap;

use cassie_binder::ast::ParsedStatement;
use cassie_binder::{definition_guard, parser};
use cassie_catalog::catalog::{IndexKind, IndexMeta};
use cassie_runtime::CassieError;

const NULL_SAFE: &str = "n IS NOT DISTINCT FROM 7";
const QUERY: &str = "SELECT n FROM t WHERE n IS NOT DISTINCT FROM 7";

enum Definition {
    CurrentStatement(Box<ParsedStatement>),
    LegacyStatement(Box<ParsedStatement>),
    Index(Box<IndexMeta>),
}

pub struct StoredDefinition {
    input: Definition,
    refusal: Option<&'static str>,
}

impl StoredDefinition {
    pub fn admit(&self) -> Result<(), CassieError> {
        match &self.input {
            Definition::CurrentStatement(query) => definition_guard::statement(query),
            Definition::LegacyStatement(query) => definition_guard::legacy_statement(query),
            Definition::Index(index) => definition_guard::index(index),
        }
    }

    pub fn should_admit_the_exact_stored_semantics_version(&self) {
        // Arrange
        let expected = self.refusal;
        // Act
        let actual = self.admit();
        // Assert
        match (expected, actual) {
            (None, Ok(())) => {}
            (Some(expected), Err(CassieError::Unsupported(message))) => {
                assert_eq!(message, expected);
            }
            (expected, actual) => panic!("expected refusal {expected:?}, got {actual:?}"),
        }
    }
}

pub fn stored_cases() -> [StoredDefinition; 4] {
    let statement = parser::parse_statement(QUERY).expect("definition query");
    [
        StoredDefinition {
            input: Definition::CurrentStatement(Box::new(statement.clone())),
            refusal: None,
        },
        StoredDefinition {
            input: Definition::LegacyStatement(Box::new(statement)),
            refusal: Some("IS [NOT] DISTINCT FROM is not supported in persisted definitions; legacy definition semantics do not admit this operator"),
        },
        StoredDefinition {
            input: Definition::Index(Box::new(encoded_index(NULL_SAFE))),
            refusal: None,
        },
        StoredDefinition {
            input: Definition::Index(Box::new(encoded_index("(SELECT count(*) FROM t)"))),
            refusal: Some("index expressions cannot contain subqueries"),
        },
    ]
}

fn encoded_index(predicate: &str) -> IndexMeta {
    let expression = parser::parse_expression(predicate).expect("indexed expression");
    IndexMeta {
        definition_semantics_version: 1,
        collection: "t".to_owned(),
        name: "by_n".to_owned(),
        field: "n".to_owned(),
        fields: vec!["n".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: Some(serde_json::to_string(&expression).expect("storage expression JSON")),
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    }
}
