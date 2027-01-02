//! `->`, `->>`, `#>` and `#>>` over a parsed document (#2056): the results of the text path,
//! without a copy of the document.
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::executor::batch::BatchRow;
use crate::executor::filter::json_scalar_leaf::document_copies;
use crate::executor::filter::{
    evaluate_expr_value_with_context, EvalContext, EvaluationMemory, Expr, Value,
};
use crate::sql::ast::BinaryOp;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::collections::HashMap;
use std::time::Instant;

const DOCUMENTS: [&str; 9] = [
    r#"{"a":1.50,"b":1e3,"c":-0.0,"d":12345678901234567890.1230,"n":null,"t":true,
        "s":"é\n\"q\"\\\u0000/","":"empty","0":"zero","arr":[1,[2,{"x":"y"}],null,-7e-2],
        "obj":{"b":1,"aa":[],"a":{"k":"v","l":{"z":0,"y":[1.0,{}]}}}}"#,
    r#"{"a":1,"obj":{"a":1,"a":{"k":1,"k":2}},"a":{"k":3}}"#,
    r#"[1,"two",null,{"k":[],"a":"in"},[[0]]]"#,
    r#""text""#,
    "7.0",
    "null",
    "true",
    "{}",
    "[]",
];
const EXPRESSIONS: [&str; 38] = [
    "doc -> 'a'",
    "doc ->> 'a'",
    "doc -> 'b'",
    "doc ->> 'c'",
    "doc ->> 'd'",
    "doc -> 'n'",
    "doc ->> 'n'",
    "doc -> 'n' -> 'x'",
    "doc -> 's'",
    "doc ->> 's'",
    "doc ->> ''",
    "doc -> 'missing'",
    "doc -> 'missing' ->> 'x'",
    "doc -> 'obj'",
    "doc ->> 'obj'",
    "doc -> 'obj' -> 'a' ->> 'k'",
    "doc -> 'obj' -> 'a' -> 'l'",
    "doc -> 'arr' -> 1 -> 1 ->> 'x'",
    "doc -> 'arr' -> -1",
    "doc -> 0",
    "doc ->> 1",
    "doc -> -1",
    "doc ->> -2",
    "doc -> 9",
    "doc -> -9",
    "doc -> 0 -> 0",
    "doc ->> NULL",
    "doc -> NULL -> 'a'",
    "doc #> '{obj,a}'",
    "doc #>> '{obj,a,k}'",
    "doc #>> '{arr,1,1,x}'",
    "doc #> '{arr,-1}'",
    "doc #> '{}'",
    "doc #>> ARRAY['arr', ' +1', '0']",
    "doc #>> ARRAY['obj', NULL]",
    "doc -> 'obj' #> '{a,l,y}' -> 0",
    "doc #> '{obj'",
    "doc -> 'obj' -> TRUE",
];

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

/// The parsed expression with its operators bound to JSONB or JSON: the last one as
/// `outer`, those before it as `inner`.
fn expression(text: &str, inner: bool, outer: bool) -> Expr {
    fn bind(expression: &mut Expr, inner: bool, outer: bool) {
        if let Expr::Binary {
            left,
            op: BinaryOp::JsonExtract { jsonb, .. },
            ..
        } = expression
        {
            *jsonb = outer;
            bind(left, inner, inner);
        }
    }
    let mut parsed = crate::sql::parser::parse_expression(text).expect("expression");
    bind(&mut parsed, inner, outer);
    parsed
}

fn row(document: &str) -> BatchRow {
    let tree = serde_json::from_str(document).expect("document");
    BatchRow::new(vec![("doc".into(), Value::Json(tree))])
}

fn context<'a>(
    functions: &'a HashMap<String, crate::catalog::FunctionMeta>,
    controls: Option<&'a QueryExecutionControls>,
    owner: Option<&'a EvaluationMemory>,
) -> EvalContext<'a> {
    EvalContext {
        params: &[],
        search_context: None,
        user_functions: functions,
        local_args: None,
        session: None,
        exists: None,
        controls,
        memory: owner,
        deletion_memory: owner,
        results: None,
    }
}

/// A document of about 4 KB with the fields `f0` to `f63`.
fn wide_document() -> String {
    let fields = (0..64)
        .map(|field| format!("\"f{field}\":{{\"v\":\"{}\"}}", "x".repeat(50)))
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(","))
}

#[test]
fn should_extract_the_same_value_from_a_parsed_document_as_from_its_text() {
    // Arrange
    let functions = HashMap::new();
    let controls = controls(10 * 1024 * 1024);
    let mut differences = Vec::new();

    // Act
    for document in DOCUMENTS {
        let row = row(document);
        for text in EXPRESSIONS {
            for (inner, outer) in [(false, false), (false, true), (true, false), (true, true)] {
                let expression = expression(text, inner, outer);
                let owner = EvaluationMemory::new(&controls).expect("owner");
                let [from_text, scanned, retained] = [
                    (None, None),
                    (Some(&controls), None),
                    (Some(&controls), Some(&owner)),
                ]
                .map(|(controls, owner)| {
                    let context = context(&functions, controls, owner);
                    evaluate_expr_value_with_context(&row, &expression, context)
                        .map_err(|error| error.to_string())
                });
                for from_tree in [scanned, retained] {
                    if from_text != from_tree {
                        let operators = (inner, outer);
                        let results = (from_text.clone(), from_tree);
                        differences.push((document, text, operators, results));
                    }
                }
            }
        }
    }

    // Assert
    assert_eq!(differences, Vec::new());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_only_the_extracted_fields_of_a_document() {
    // Arrange
    let functions = HashMap::new();
    let document = wide_document();
    let row = row(&document);
    let controls = controls(10 * 1024 * 1024);
    let owner = EvaluationMemory::new(&controls).expect("owner");

    // Act
    let fields = (0..10)
        .map(|field| {
            let expression = expression(&format!("doc -> 'f{field}' ->> 'v'"), true, true);
            let context = context(&functions, Some(&controls), Some(&owner));
            evaluate_expr_value_with_context(&row, &expression, context).expect("field")
        })
        .collect::<Vec<_>>();
    let retained = owner.bytes();
    let peak = controls.peak_query_memory_bytes();
    drop(owner);

    // Assert
    assert_eq!(fields, vec![Value::String("x".repeat(50)); 10]);
    assert!((500..document.len()).contains(&retained), "{retained}");
    assert!(peak < document.len(), "{peak}");
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_not_write_the_document_of_a_scanned_row_as_text() {
    // Arrange
    let functions = HashMap::new();
    let row = row(&wide_document());
    let controls = controls(10 * 1024 * 1024);
    // A plain scan evaluates its expressions without an owner for their results.
    let context = context(&functions, Some(&controls), None);
    let before = document_copies();

    // Act
    let fields = (0..10)
        .map(|field| {
            let expression = expression(&format!("doc -> 'f{field}' ->> 'v'"), true, true);
            evaluate_expr_value_with_context(&row, &expression, context).expect("field")
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(fields, vec![Value::String("x".repeat(50)); 10]);
    assert_eq!(document_copies() - before, 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_extract_a_field_in_a_budget_smaller_than_the_document() {
    // Arrange
    let functions = HashMap::new();
    let document = wide_document();
    let row = row(&document);
    let controls = controls(document.len() / 2);

    // Act
    let results = ["doc -> 'f9' ->> 'v'", "doc #>> '{f9,v}'"].map(|text| {
        let owner = EvaluationMemory::new(&controls).expect("owner");
        let context = context(&functions, Some(&controls), Some(&owner));
        evaluate_expr_value_with_context(&row, &expression(text, true, true), context)
            .map_err(|error| error.to_string())
    });
    let owner = EvaluationMemory::new(&controls).expect("owner");
    let whole = evaluate_expr_value_with_context(
        &row,
        &expression("doc #> '{}'", true, true),
        context(&functions, Some(&controls), Some(&owner)),
    );
    drop(owner);

    // Assert
    assert_eq!(results, [(); 2].map(|()| Ok(Value::String("x".repeat(50)))));
    assert!(whole.is_err(), "the whole document exceeds the budget");
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_stop_an_extraction_when_its_query_is_canceled() {
    // Arrange
    let functions = HashMap::new();
    let row = row(&wide_document());
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    let owner = EvaluationMemory::new(&controls).expect("owner");
    cancel.cancel();

    // Act
    let result = evaluate_expr_value_with_context(
        &row,
        &expression("doc -> 'f9' ->> 'v'", true, true),
        context(&functions, Some(&controls), Some(&owner)),
    );
    drop(owner);

    // Assert
    let error = result.expect_err("canceled").to_string();
    assert!(error.contains("cancel"), "{error}");
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn database(budget: usize) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = budget;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

#[test]
fn should_not_write_the_document_of_a_rollup_row_as_text() {
    // Arrange
    let (cassie, session) = database(10 * 1024 * 1024);
    let run = |sql: &str| {
        let result = cassie.execute_sql(&session, sql, vec![]);
        result.expect("statement").rows().to_vec()
    };
    let query =
        "SELECT time_bucket('1 hour', at), g ->> 'f1', g -> 'f2' ->> 'v', COUNT(*) AS total \
                 FROM events GROUP BY time_bucket('1 hour', at), g \
                 ORDER BY g ->> 'f3'";
    run("CREATE TABLE events (id BIGINT PRIMARY KEY, at TIMESTAMP, g JSONB)");
    run(&format!(
        "INSERT INTO events VALUES (1, '2026-01-01T00:10:00', '{}')",
        wide_document()
    ));
    let from_table = run(query);
    run(
        "CREATE ROLLUP hourly ON events USING time_bucket('1 hour', at) GROUP BY g \
         AGGREGATES COUNT(*) AS total",
    );
    run("REFRESH ROLLUP hourly");
    let plan = format!("{:?}", run(&format!("EXPLAIN {query}")));
    let before = document_copies();

    // Act
    let from_rollup = run(query);

    // Assert
    assert!(
        plan.contains("rollup_rewrite=postgres.public.hourly"),
        "{plan}"
    );
    assert_eq!(document_copies() - before, 0);
    assert_eq!(from_rollup, from_table);
}

#[test]
fn should_refuse_a_selector_over_the_budget_after_a_missing_key() {
    // Arrange
    let (cassie, session) = database(256 * 1024);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]);
    let selector = ["k"; 16].join(" || ");
    run("CREATE TABLE t (id BIGINT PRIMARY KEY, doc JSONB, k TEXT)").expect("table");
    let key = "k".repeat(20_000);
    run(&format!(
        r#"INSERT INTO t VALUES (1, '{{"a": 1}}', '{key}')"#
    ))
    .expect("row");

    // Act
    let refused = [
        format!("SELECT doc -> 'missing' ->> ({selector}) FROM t"),
        format!("SELECT doc -> NULL ->> ({selector}) FROM t"),
        format!("SELECT id FROM t WHERE (doc -> 'missing' ->> ({selector})) IS NULL"),
    ]
    .map(|sql| run(&sql).map(|result| result.rows().len()));
    let accepted = run("SELECT doc -> 'missing' ->> k FROM t").expect("small selector");

    // Assert
    for result in refused {
        let error = result.expect_err("over the budget").to_string();
        assert!(error.contains("memory budget"), "{error}");
    }
    assert_eq!(accepted.rows(), [vec![Value::Null]]);
}
