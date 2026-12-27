use crate::ast::{DoBlock, DoCondition, DoStep, QueryStatement, SessionObjectStatement};
use crate::parser::parse_statement;

fn block(body: &str) -> DoBlock {
    let parsed = parse_statement(&format!("DO $$ {body} $$")).expect(body);
    match parsed.statement {
        QueryStatement::SessionObject(SessionObjectStatement::Do(block)) => block,
        other => panic!("{other:?}"),
    }
}

/// Refs #2552.
#[test]
fn should_read_nested_blocks_as_well_as_branches() {
    // Arrange
    let body = "BEGIN -- a ; comment\n IF CASE WHEN true THEN 1 END = 1 THEN NULL; ELSIF false THEN \
                BEGIN INSERT INTO t VALUES (';'); EXCEPTION WHEN unique_violation OR data_exception \
                THEN NULL; WHEN OTHERS THEN PERFORM 1; END; ELSE PERFORM 2; END IF; END";

    // Act
    let parsed = block(body);

    // Assert
    let [DoStep::If {
        branches,
        otherwise,
    }] = parsed.steps.as_slice()
    else {
        panic!("{parsed:?}");
    };
    assert_eq!(branches[0].0, "CASE WHEN true THEN 1 END = 1");
    assert_eq!(otherwise, &[DoStep::Perform("2".into())]);
    let [DoStep::Block(inner)] = branches[1].1.as_slice() else {
        panic!("{branches:?}");
    };
    assert_eq!(
        inner.steps,
        [DoStep::Sql("INSERT INTO t VALUES (';')".into())]
    );
    assert_eq!(
        inner.handlers[0].conditions,
        [
            DoCondition::State("23505".into()),
            DoCondition::Class("22".into())
        ]
    );
    assert_eq!(inner.handlers[1].conditions, [DoCondition::Others]);
}

/// Refs #2552.
#[test]
fn should_name_what_a_do_body_cannot_have() {
    // Arrange
    let refused = [
        ("DECLARE x INT; BEGIN NULL; END", "DECLARE"),
        ("BEGIN FOR i IN 1..2 LOOP NULL; END LOOP; END", "FOR"),
        ("BEGIN RAISE NOTICE 'x'; END", "RAISE"),
        ("BEGIN EXECUTE 'SELECT 1'; END", "EXECUTE"),
        ("BEGIN x := 1; END", "VARIABLES"),
        ("BEGIN COMMIT; END", "COMMIT"),
        ("BEGIN SELECT 1; END", "no destination"),
        ("BEGIN NULL; EXCEPTION WHEN nope THEN NULL; END", "nope"),
        ("BEGIN NULL END", "END"),
        ("BEGIN IF true THEN NULL; END;", "\";\""),
        ("BEGIN INSERT INTO; END", "INSERT"),
    ];

    for (body, named) in refused {
        // Act
        let error = parse_statement(&format!("DO $$ {body} $$"))
            .expect_err(body)
            .to_string();

        // Assert
        assert!(error.contains(named), "{body}: {error}");
    }
}
