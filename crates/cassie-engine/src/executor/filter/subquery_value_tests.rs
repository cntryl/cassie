use std::cell::Cell;
use std::collections::HashMap;

use super::{looked_up, quantified, scalar_from_value, EvalContext};
use crate::app::Cassie;
use crate::catalog::FunctionMeta;
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::{BinaryOp, SubqueryRows};
use crate::types::extended::numeric::Numeric;
use crate::types::typed::TypedValue;
use crate::types::Value;
use cassie_catalog::membership::MembershipIndex;
use cassie_runtime::controls::QueryExecutionControls;

thread_local! {
    static COMPARISONS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn observe_comparison() {
    COMPARISONS.set(COMPARISONS.get() + 1);
}

/// The first column of what `sql` returns, and how many rows of subquery
/// results it compared one by one.
fn compared(cassie: &Cassie, sql: &str) -> (Vec<Value>, usize) {
    let session = cassie.create_session("tester", None);
    COMPARISONS.set(0);
    let result = cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    let values = result.rows().iter().map(|row| row[0].clone()).collect();
    (values, COMPARISONS.get())
}

fn fixture() -> Cassie {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE a (id BIGINT PRIMARY KEY, name TEXT, amount NUMERIC(10,2), day DATE)",
        "CREATE TABLE b (id BIGINT PRIMARY KEY, name TEXT, amount NUMERIC(10,2), day DATE)",
        "INSERT INTO a SELECT i, 'n' || i, i, DATE '2026-01-01' + i::int FROM generate_series(1, 60) AS g(i)",
        "INSERT INTO b SELECT i, 'n' || i, i, DATE '2026-01-01' + i::int FROM generate_series(31, 90) AS g(i)",
    ] {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    cassie
}

#[test]
fn should_look_up_membership_instead_of_comparing_every_row() {
    // Arrange
    let cassie = fixture();
    let queries = [
        "SELECT count(*) FROM a WHERE id IN (SELECT id FROM b)",
        "SELECT count(*) FROM a WHERE name IN (SELECT name FROM b)",
        "SELECT count(*) FROM a WHERE amount IN (SELECT amount FROM b)",
        "SELECT count(*) FROM a WHERE day IN (SELECT day FROM b)",
        "SELECT count(*) FROM a WHERE (id, name) IN (SELECT id, name FROM b)",
        "SELECT count(*) FROM a WHERE id NOT IN (SELECT id FROM b)",
        "SELECT count(*) FROM a WHERE id <> ALL (SELECT id FROM b)",
    ];

    // Act
    let answers = queries.map(|sql| compared(&cassie, sql));

    // Assert
    assert_eq!(
        answers,
        [30; 7].map(|matches| (vec![Value::Int64(matches)], 0))
    );
}

/// Values of each kind the index covers, with every spelling of a value that
/// `=` treats as the same one.
fn kinds() -> Vec<Vec<Value>> {
    let text = |values: &[&str]| {
        values
            .iter()
            .map(|value| Value::String((*value).to_owned()))
            .collect::<Vec<_>>()
    };
    let session = crate::types::extended::temporal::default_session();
    let kind = TypedValue::Numeric(Numeric::zero()).kind().expect("kind");
    let numeric = |values: &[&str]| {
        values
            .iter()
            .map(|value| Value::Typed(kind.parse_text_in(value, session).expect("numeric")))
            .collect::<Vec<_>>()
    };
    let typed = |make: fn(i64) -> TypedValue| {
        [0, 1, -1, 2, 86_400_000_000, i64::MIN, i64::MAX, 7, 8, 9]
            .map(|value| Value::Typed(make(value)))
            .to_vec()
    };
    vec![
        [0, 1, -1, 2, i64::MIN, i64::MAX, 9_007_199_254_740_993, 3, 4]
            .map(Value::Int64)
            .to_vec(),
        text(&[
            "",
            "a",
            "A",
            "a ",
            "1",
            "1.0",
            "2026-01-01",
            "2026-01-01 00:00:00",
            "2026-01-01T00:00:00Z",
            "2026-01-01 00:00:00.000000",
            "2026-01-01T01:00:00+01:00",
            "true",
        ]),
        [true, false]
            .repeat(5)
            .into_iter()
            .map(Value::Bool)
            .collect(),
        numeric(&[
            "0",
            "-0",
            "1",
            "1.0",
            "1.00",
            "NaN",
            "0.1",
            "0.10",
            "-1",
            "1e30",
            "9007199254740993",
        ]),
        typed(|value| TypedValue::Date(i32::try_from(value).unwrap_or(i32::MAX))),
        typed(TypedValue::Time),
        typed(TypedValue::Timestamp),
        typed(TypedValue::TimestampTz),
    ]
}

fn context(functions: &HashMap<String, FunctionMeta>) -> EvalContext<'_> {
    EvalContext {
        params: &[],
        search_context: None,
        user_functions: functions,
        local_args: None,
        session: None,
        exists: None,
        controls: None,
        memory: None,
        deletion_memory: None,
    }
}

fn result_rows(rows: Vec<Vec<Value>>) -> SubqueryRows {
    let limits = CassieRuntimeConfig::default().limits;
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let width = rows[0].len();
    let index = MembershipIndex::build(&rows, width, &controls).expect("index");
    SubqueryRows {
        rows,
        index,
        memory: None,
    }
}

#[test]
fn should_answer_a_lookup_as_the_operator_does() {
    // Arrange
    let kinds = kinds();
    let mut probes = kinds.concat();
    probes.extend([
        Value::Null,
        Value::Float64(1.0),
        Value::Float64(f64::NAN),
        Value::Json(serde_json::json!("a")),
    ]);
    let mut lists = Vec::new();
    for kind in &kinds {
        // Leave the first values out so that they are looked for in vain.
        let single = |value: &Value| vec![value.clone()];
        let mut rows = kind.iter().skip(1).map(single).collect::<Vec<_>>();
        rows.extend(rows.clone());
        lists.push(rows.clone());
        rows.push(vec![Value::Null]);
        lists.push(rows);
    }
    let functions = HashMap::new();
    let context = context(&functions);

    // Act
    let mut looked_up_answers = 0;
    let mut wrong = Vec::new();
    for rows in lists.into_iter().map(result_rows) {
        assert!(rows.index.is_some());
        for probe in &probes {
            for (op, all) in [(BinaryOp::Eq, false), (BinaryOp::NotEq, true)] {
                let left = [scalar_from_value(probe)];
                let Some(answer) = looked_up(&left, &op, all, &rows).expect("lookup") else {
                    continue;
                };
                looked_up_answers += 1;
                let expected = quantified(&left, &op, all, &rows.rows, context).expect("operator");
                if answer != expected {
                    wrong.push((probe.clone(), rows.rows.clone(), answer, expected));
                }
            }
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{wrong:?}");
    // Every value is looked up in both lists of its own kind, by both operators.
    assert_eq!(looked_up_answers, kinds.concat().len() * 4);
}

#[test]
fn should_answer_a_row_lookup_as_the_operator_does() {
    // Arrange
    let fields = [Value::Null, Value::Int64(1), Value::Int64(2)];
    let names = [
        Value::Null,
        Value::String("a".into()),
        Value::String("b".into()),
    ];
    let pairs = fields
        .iter()
        .flat_map(|field| {
            names
                .iter()
                .map(move |name| vec![field.clone(), name.clone()])
        })
        .collect::<Vec<_>>();
    let functions = HashMap::new();
    let context = context(&functions);

    // Act
    let mut wrong = Vec::new();
    for left_out in 0..pairs.len() {
        let mut rows = pairs.clone();
        rows.remove(left_out);
        rows.push(rows[0].clone());
        let rows = result_rows(rows);
        for probe in &pairs {
            let left = probe.iter().map(scalar_from_value).collect::<Vec<_>>();
            let answer = looked_up(&left, &BinaryOp::Eq, false, &rows).expect("lookup");
            let expected =
                quantified(&left, &BinaryOp::Eq, false, &rows.rows, context).expect("operator");
            if answer.is_some_and(|answer| answer != expected) {
                wrong.push((probe.clone(), left_out, answer, expected));
            }
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{wrong:?}");
}
