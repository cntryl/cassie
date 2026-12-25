use crate::ast::{Expr, IdentifierPath, QuerySource, TableSampleMethod};
use crate::SqlErrorKind;

use super::parse_query_source;

#[test]
fn should_parse_bernoulli_table_sample() {
    // Arrange
    let sql = "public.events TABLESAMPLE BERNOULLI (25)";

    // Act
    let source = parse_query_source(sql).expect("BERNOULLI source parses");

    // Assert
    let expected_relation = QuerySource::Collection(
        IdentifierPath::parse("public.events").expect("qualified relation path parses"),
    );
    assert!(matches!(
        source,
        QuerySource::TableSample {
            source: sampled_source,
            method: TableSampleMethod::Bernoulli,
            rate: Expr::IntegerLiteral(25),
            repeatable: None,
        } if *sampled_source == expected_relation
    ));
}

#[test]
fn should_parse_system_table_sample() {
    // Arrange
    let sql = "public.events TABLESAMPLE SYSTEM (10)";

    // Act
    let source = parse_query_source(sql).expect("SYSTEM source parses");

    // Assert
    let expected_relation = QuerySource::Collection(
        IdentifierPath::parse("public.events").expect("qualified relation path parses"),
    );
    assert!(matches!(
        source,
        QuerySource::TableSample {
            source: sampled_source,
            method: TableSampleMethod::System,
            rate: Expr::IntegerLiteral(10),
            repeatable: None,
        } if *sampled_source == expected_relation
    ));
}

#[test]
fn should_parse_table_sample_rate_expression() {
    // Arrange
    let sql = "events TABLESAMPLE BERNOULLI (10 + $1)";

    // Act
    let source = parse_query_source(sql).expect("sample rate expression parses");

    // Assert
    let QuerySource::TableSample { rate, .. } = source else {
        panic!("source should be TABLESAMPLE")
    };
    assert!(rate.structurally_eq(&Expr::Binary {
        left: Box::new(Expr::IntegerLiteral(10)),
        op: crate::ast::BinaryOp::Add,
        right: Box::new(Expr::Param(0)),
    }));
}

#[test]
fn should_parse_table_sample_repeatable_seed() {
    // Arrange
    let sql = "events TABLESAMPLE BERNOULLI (10) REPEATABLE ($2)";

    // Act
    let source = parse_query_source(sql).expect("repeatable sample parses");

    // Assert
    let QuerySource::TableSample {
        repeatable: Some(seed),
        ..
    } = source
    else {
        panic!("sample should carry a repeatable seed")
    };
    assert!(seed.structurally_eq(&Expr::Param(1)));
}

#[test]
fn should_parse_table_sample_relation_aliases() {
    // Arrange
    let sql = "public.events TABLESAMPLE BERNOULLI (10) AS sampled (event_id, payload)";

    // Act
    let source = parse_query_source(sql).expect("sampled alias parses");

    // Assert
    let QuerySource::Aliased {
        source,
        alias,
        column_aliases,
    } = source
    else {
        panic!("alias should wrap the sampled source")
    };
    assert_eq!(alias, "sampled");
    assert_eq!(column_aliases, ["event_id", "payload"]);
    let QuerySource::TableSample { source, .. } = *source else {
        panic!("alias source should be TABLESAMPLE")
    };
    assert_eq!(
        *source,
        QuerySource::Collection(
            IdentifierPath::parse("public.events").expect("qualified relation path parses")
        )
    );
}

#[test]
fn should_parse_a_table_alias_before_table_sample() {
    // Arrange
    let standard = "public.events AS sampled (event_id) TABLESAMPLE BERNOULLI (10)";
    let trailing = "public.events TABLESAMPLE BERNOULLI (10) AS sampled (event_id)";

    // Act
    let source = parse_query_source(standard).expect("alias before the sample parses");

    // Assert
    assert_eq!(
        source,
        parse_query_source(trailing).expect("alias after the sample parses")
    );
}

#[test]
fn should_reject_a_sampled_table_given_two_aliases() {
    // Arrange
    let sql = "events x TABLESAMPLE BERNOULLI (10) y";

    // Act
    let error = parse_query_source(sql).expect_err("second alias is rejected");

    // Assert
    assert_eq!(error.kind(), SqlErrorKind::Syntax);
}

#[test]
fn should_compare_table_sample_sources_structurally() {
    // Arrange
    let same_sample =
        parse_query_source("events TABLESAMPLE SYSTEM (10) REPEATABLE (4)").expect("sample parses");
    let changed_rate = parse_query_source("events TABLESAMPLE SYSTEM (11) REPEATABLE (4)")
        .expect("sample with another rate parses");

    // Act
    let same_sample_is_equal = same_sample == same_sample.clone();
    let different_rate_is_equal = same_sample == changed_rate;

    // Assert
    assert!(same_sample_is_equal);
    assert!(!different_rate_is_equal);
}

#[test]
fn should_reject_malformed_table_sample_clauses() {
    // Arrange
    let malformed = [
        "events TABLESAMPLE (10)",
        "events TABLESAMPLE OTHER (10)",
        "events TABLESAMPLE BERNOULLI",
        "events TABLESAMPLE BERNOULLI ()",
        "events TABLESAMPLE BERNOULLI (10",
        "events TABLESAMPLE BERNOULLI (10) REPEATABLE",
        "events TABLESAMPLE SYSTEM (10) REPEATABLE ()",
        "events TABLESAMPLE SYSTEM (10) REPEATABLE (4",
    ];

    // Act
    let errors = malformed
        .iter()
        .map(|sql| parse_query_source(sql).expect_err("malformed clause is rejected"))
        .collect::<Vec<_>>();

    // Assert
    assert!(errors
        .iter()
        .all(|error| error.kind() == SqlErrorKind::Syntax));
}

#[test]
fn should_group_comma_items_as_cross_join_over_inner_join_given_join_after_comma() {
    // Arrange
    let sql = "a, b JOIN c ON b.id = c.id";

    // Act
    let source = parse_query_source(sql).expect("comma list with a join parses");

    // Assert
    let QuerySource::Join {
        left, right, kind, ..
    } = source
    else {
        panic!("comma list must parse as a join");
    };
    assert_eq!(kind, crate::ast::JoinKind::Cross);
    assert!(matches!(*left, QuerySource::Collection(_)));
    assert!(matches!(
        *right,
        QuerySource::Join {
            kind: crate::ast::JoinKind::Inner,
            ..
        }
    ));
}

#[test]
fn should_bind_a_cross_join_before_the_following_join_condition() {
    // Arrange
    let sql = "a CROSS JOIN b JOIN c ON a.id = c.id";

    // Act
    let source = parse_query_source(sql).expect("mixed join chain parses");

    // Assert
    let QuerySource::Join {
        left,
        right,
        kind: crate::ast::JoinKind::Inner,
        ..
    } = source
    else {
        panic!("the final JOIN must own the ON condition");
    };
    assert!(matches!(*right, QuerySource::Collection(_)));
    assert!(matches!(
        *left,
        QuerySource::Join {
            kind: crate::ast::JoinKind::Cross,
            ..
        }
    ));
}

#[test]
fn should_fold_three_comma_items_left_associatively() {
    // Arrange
    let sql = "a, b, c";

    // Act
    let source = parse_query_source(sql).expect("three comma items parse");

    // Assert
    let QuerySource::Join { left, right, .. } = source else {
        panic!("comma list must parse as a join");
    };
    assert!(matches!(*left, QuerySource::Join { .. }));
    assert!(matches!(*right, QuerySource::Collection(_)));
}
