#![allow(unused_imports, dead_code)]
use cassie_engine::catalog::{Catalog, CollectionStorageMode, IndexKind, IndexMeta};
use cassie_engine::planner::{logical, optimizer, physical};
use cassie_engine::sql::ast::{
    BinaryOp, Expr, InsertSource, JoinKind, ParsedStatement, QuerySource, QueryStatement,
    SelectItem, SelectStatement, SortDirection,
};
use cassie_engine::sql::binder::BoundStatement;
use cassie_engine::sql::{binder, parser};
use cassie_engine::types::{DataType, FieldSchema};
use cassie_planner::physical::Operator;
use cassie_runtime::CassieError;
use std::collections::BTreeMap;

fn register_test_collection(catalog: &Catalog, name: &str) {
    let schema = vec![
        FieldSchema {
            name: "title".to_string(),
            data_type: DataType::Text,
            nullable: true,
        },
        FieldSchema {
            name: "body".to_string(),
            data_type: DataType::Text,
            nullable: true,
        },
    ];

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        catalog.register_collection(
            name,
            schema
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect(),
        );
    });
}

fn register_scalar_index(catalog: &Catalog, collection: &str, name: &str, fields: Vec<&str>) {
    let fields = fields
        .into_iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    catalog.register_index(IndexMeta {
        definition_semantics_version: 0,
        collection: collection.to_string(),
        name: name.to_string(),
        field: fields.first().cloned().unwrap_or_default(),
        fields,
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    });
}

#[test]
fn should_plan_select_collection_projection_filter_limit_offset() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_projection");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "SELECT title, body FROM planner_projection WHERE title = 'alpha' ORDER BY title DESC LIMIT 2 OFFSET 1",
            )
            .unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();
            let plan = logical::plan(&bound).unwrap();

            // Act
            // assertions are direct on the logical plan shape

            // Assert
            assert_eq!(plan.collection, "planner_projection");
            assert_eq!(plan.projection.len(), 2);
            assert!(matches!(
                &plan.projection[0],
                SelectItem::Column { name, alias } if name == "title" && alias.is_none()
            ));
            assert!(matches!(
                &plan.projection[1],
                SelectItem::Column { name, alias } if name == "body" && alias.is_none()
            ));
            assert!(plan.filter.is_some());
            assert_eq!(plan.order.len(), 1);
            assert!(matches!(
                &plan.order[0].expr,
                Expr::Column(field) if field == "title"
            ));
            assert!(matches!(plan.order[0].direction, SortDirection::Desc));
            assert_eq!(plan.limit_value(), Some(2));
            assert_eq!(plan.offset_value(), Some(1));
        });
}

#[test]
fn should_preserve_offset_shape_in_optimizer() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_offset_shape");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let plans = [
            "SELECT title FROM planner_offset_shape ORDER BY title ASC LIMIT 3",
            "SELECT title FROM planner_offset_shape ORDER BY title ASC LIMIT 3 OFFSET 500",
        ]
        .map(|sql| {
            let parsed = parser::parse_statement(sql).unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();
            logical::plan(&bound).unwrap()
        });

        // Act
        let [without_offset, with_offset] = plans.map(optimizer::optimize);

        // Assert
        assert_eq!(without_offset.offset_value(), None);
        assert_eq!(with_offset.offset_value(), Some(500));
    });
}

#[test]
fn should_omit_offset_node_without_clause() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_default_offset_operator");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let parsed = parser::parse_statement(
            "SELECT id FROM planner_default_offset_operator ORDER BY id ASC LIMIT 5",
        )
        .unwrap();
        let bound = binder::bind(parsed, &catalog).unwrap();
        let mut logical = logical::plan(&bound).unwrap();
        logical::rewrite_reserved_id_references(&mut logical, &catalog);

        // Act
        let optimized = optimizer::optimize(logical);
        let physical_plan =
            cassie_planner::physical::build::<_, cassie_catalog::CollectionSchema>(optimized);

        // Assert
        assert_eq!(physical_plan.operators.len(), 4);
        assert!(matches!(
            physical_plan.operators.get(3),
            Some(Operator::Limit)
        ));
        assert!(!physical_plan.operators.contains(&Operator::Offset));
    });
}

#[test]
fn should_preserve_column_store_storage_mode_in_create_table_logical_command() {
    // Arrange
    let catalog = Catalog::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "CREATE TABLE planner_column_store_docs (id TEXT, title TEXT) WITH (storage = column_store)",
            )
            .expect("parse should succeed");
            let bound = binder::bind(parsed, &catalog).expect("bind should succeed");

            // Act
            let logical = logical::plan(&bound).expect("logical plan");

            // Assert
            let Some(cassie_engine::planner::logical::LogicalCommand::CreateTable(statement)) = logical.command
            else {
                panic!("expected create table logical command");
            };
            assert_eq!(statement.table, "planner_column_store_docs");
            assert_eq!(statement.storage_mode, CollectionStorageMode::ColumnStore);
        });
}

#[test]
fn should_keep_collection_clause_values_in_logical_plan() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_clauses");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "SELECT * FROM planner_clauses WHERE body = 'hello' ORDER BY title ASC LIMIT 1 OFFSET 2",
            )
            .unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();

            // Act
            let mut logical = logical::plan(&bound).unwrap();
            logical::rewrite_reserved_id_references(&mut logical, &catalog);

            // Assert
            assert_eq!(logical.collection, "planner_clauses");
            assert_eq!(logical.projection.len(), 2);
            for (item, expected) in logical.projection.iter().zip(["title", "body"]) {
                assert!(matches!(
                    item,
                    SelectItem::Column { name, alias }
                        if name == expected && alias.as_deref() == Some(expected)
                ));
            }
            assert_eq!(logical.limit_value(), Some(1));
            assert_eq!(logical.offset_value(), Some(2));
            assert_eq!(logical.order.len(), 1);

            match logical.filter.as_ref().expect("filter should exist") {
                Expr::Binary { left, right, op } => {
                    assert!(matches!(op, BinaryOp::Eq));
                    assert!(matches!(left.as_ref(), Expr::Column(name) if name == "body"));
                    assert!(matches!(right.as_ref(), Expr::StringLiteral(query) if query == "hello"));
                }
                _ => panic!("expected filter expression"),
            }

            assert!(matches!(
                &logical.order[0].expr,
                Expr::Column(field) if field == "title"
            ));
            assert!(matches!(logical.order[0].direction, SortDirection::Asc));
        });
}

#[test]
fn should_reject_invalid_logical_plan_shape_missing_collection() {
    // Arrange
    let bound = BoundStatement {
        statement: ParsedStatement {
            raw_sql: "SELECT id FROM  LIMIT 1".to_string(),
            statement: QueryStatement::Select(Box::new(SelectStatement {
                source: QuerySource::Collection(
                    cassie_engine::sql::IdentifierPath::from_components(Vec::new()),
                ),
                ctes: vec![],
                recursive: false,
                distinct: false,
                distinct_on: Vec::new(),
                projection: vec![SelectItem::Column {
                    name: "id".to_string(),
                    alias: None,
                }],
                filter: None,
                group_by: vec![],
                grouping_subtotal: false,
                having: None,
                order: vec![],
                limit: Some(Expr::IntegerLiteral(1)),
                offset: Some(Expr::IntegerLiteral(0)),
                set: None,
            })),
        },
        indexes: Vec::new(),
    };

    // Act
    let result = logical::plan(&bound);

    // Assert
    let error = result.unwrap_err();
    match error {
        CassieError::Planner(message) => assert!(message.contains("source")),
        other => panic!("unexpected error variant: {other:?}"),
    }
}

#[test]
fn should_plan_a_zero_column_projection_when_the_select_list_is_empty() {
    // Arrange
    let bound = BoundStatement {
        statement: ParsedStatement {
            raw_sql: "SELECT FROM planner_projectionless".to_string(),
            statement: QueryStatement::Select(Box::new(SelectStatement {
                source: QuerySource::Collection(
                    cassie_engine::sql::IdentifierPath::parse("planner_projectionless")
                        .expect("relation path"),
                ),
                ctes: vec![],
                recursive: false,
                distinct: false,
                distinct_on: Vec::new(),
                projection: vec![],
                filter: None,
                group_by: vec![],
                grouping_subtotal: false,
                having: None,
                order: vec![],
                limit: Some(Expr::IntegerLiteral(1)),
                offset: Some(Expr::IntegerLiteral(0)),
                set: None,
            })),
        },
        indexes: Vec::new(),
    };

    // Act
    let result = logical::plan(&bound);

    // Assert
    let plan = result.expect("zero-column plan");
    assert_eq!(plan.collection, "planner_projectionless");
    assert!(plan.projection.is_empty());
}

#[test]
fn should_reject_invalid_logical_plan_shape_negative_offset() {
    // Arrange
    let bound = BoundStatement {
        statement: ParsedStatement {
            raw_sql: "SELECT id FROM planner_negative_offset".to_string(),
            statement: QueryStatement::Select(Box::new(SelectStatement {
                source: QuerySource::Collection(
                    cassie_engine::sql::IdentifierPath::parse("planner_negative_offset")
                        .expect("relation path"),
                ),
                ctes: vec![],
                recursive: false,
                distinct: false,
                distinct_on: Vec::new(),
                projection: vec![SelectItem::Column {
                    name: "id".to_string(),
                    alias: None,
                }],
                filter: None,
                group_by: vec![],
                grouping_subtotal: false,
                having: None,
                order: vec![],
                limit: Some(Expr::IntegerLiteral(10)),
                offset: Some(Expr::IntegerLiteral(-1)),
                set: None,
            })),
        },
        indexes: Vec::new(),
    };

    // Act
    let result = logical::plan(&bound);

    // Assert
    let error = result.unwrap_err();
    match error {
        CassieError::Planner(message) => assert!(message.contains("offset")),
        other => panic!("unexpected error variant: {other:?}"),
    }
}

#[test]
fn should_reject_invalid_logical_plan_shape_negative_limit() {
    // Arrange
    let bound = BoundStatement {
        statement: ParsedStatement {
            raw_sql: "SELECT id FROM planner_negative_limit".to_string(),
            statement: QueryStatement::Select(Box::new(SelectStatement {
                source: QuerySource::Collection(
                    cassie_engine::sql::IdentifierPath::parse("planner_negative_limit")
                        .expect("relation path"),
                ),
                ctes: vec![],
                recursive: false,
                distinct: false,
                distinct_on: Vec::new(),
                projection: vec![SelectItem::Column {
                    name: "id".to_string(),
                    alias: None,
                }],
                filter: None,
                group_by: vec![],
                grouping_subtotal: false,
                having: None,
                order: vec![],
                limit: Some(Expr::IntegerLiteral(-10)),
                offset: Some(Expr::IntegerLiteral(0)),
                set: None,
            })),
        },
        indexes: Vec::new(),
    };

    // Act
    let result = logical::plan(&bound);

    // Assert
    let error = result.unwrap_err();
    match error {
        CassieError::Planner(message) => assert!(message.contains("limit")),
        other => panic!("unexpected error variant: {other:?}"),
    }
}

#[test]
fn should_be_deterministic_for_repeated_planning_of_same_query() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_repeat_logical");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "SELECT title FROM planner_repeat_logical WHERE title = 'gamma' ORDER BY title ASC LIMIT 3 OFFSET 1",
            )
            .unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();

            // Act
            let first = logical::plan(&bound).unwrap();
            let second = logical::plan(&bound).unwrap();

            // Assert
            assert_eq!(format!("{first:?}"), format!("{:?}", second));
        });
}

#[test]
fn should_be_deterministic_for_repeated_optimization_of_same_logical_plan() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_repeat_optimizer");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "SELECT title FROM planner_repeat_optimizer WHERE title = 'gamma' ORDER BY title ASC LIMIT 3",
            )
            .unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();
            let logical_plan = logical::plan(&bound).unwrap();

            // Act
            let first = optimizer::optimize(logical_plan.clone());
            let second = optimizer::optimize(logical_plan);

            // Assert
            assert_eq!(format!("{first:?}"), format!("{:?}", second));
            assert_eq!(first.offset_value(), None);
            assert_eq!(second.offset_value(), None);
        });
}

#[test]
fn should_plan_non_recursive_cte_source_as_logical_source() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_cte_source");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let parsed = parser::parse_statement(
            "WITH docs_cte AS (SELECT title FROM planner_cte_source) SELECT title FROM docs_cte",
        )
        .unwrap();
        let bound = binder::bind(parsed, &catalog).unwrap();

        // Act
        let mut logical = logical::plan(&bound).unwrap();
        logical::rewrite_reserved_id_references(&mut logical, &catalog);

        // Assert
        assert_eq!(logical.ctes.len(), 1);
        assert_eq!(logical.source, QuerySource::Cte("docs_cte".to_string()));
        assert_eq!(logical.collection, "docs_cte");
        assert_eq!(logical.ctes[0].name, "docs_cte");
    });
}

#[test]
fn should_preserve_recursive_cte_aliases_in_logical_plan() {
    // Arrange
    let catalog = Catalog::new();
    register_test_collection(&catalog, "planner_recursive_aliases");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
            let parsed = parser::parse_statement(
                "WITH RECURSIVE seq(id) AS (SELECT id FROM planner_recursive_aliases UNION ALL SELECT id FROM seq) SELECT id FROM seq",
            )
            .unwrap();
            let bound = binder::bind(parsed, &catalog).unwrap();

            // Act
            let mut logical = logical::plan(&bound).unwrap();
            logical::rewrite_reserved_id_references(&mut logical, &catalog);

            // Assert
            assert_eq!(logical.ctes.len(), 1);
            assert_eq!(logical.ctes[0].aliases, vec!["id".to_string()]);
            assert_eq!(logical.ctes[0].name, "seq");
            let recursive = matches!(
                logical.ctes[0].query,
                cassie_engine::sql::ast::CteQuery::Recursive { .. }
            );
            assert!(recursive);
        });
}
