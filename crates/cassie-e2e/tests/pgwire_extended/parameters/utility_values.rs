//! A statement that carries a query takes the values of an extended-protocol
//! request: `DECLARE`, `CREATE TABLE AS` and `EXPLAIN` over it, as `CALL` takes
//! them for its arguments. The expected answers are those of PostgreSQL 18.6,
//! where `EXECUTE` arguments take none.

use cassie::types::Value;

use crate::support_pgwire as wire;
use crate::support_sql_fixture::sql_fixture;
use crate::support_wire_sessions::{
    text_rows, with_wire_fixture, Frames, Rows, WireFixture, WireSession,
};

const INT8: i32 = 20;
const INT2: i32 = 21;
const INT4: i32 = 23;
const TEXT: i32 = 25;

const TABLE: [&str; 2] = [
    "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
    "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
];

const DECLARE_FROM: &str = "DECLARE c CURSOR FOR SELECT id, v FROM t WHERE id >= $1 ORDER BY id";

/// A connection whose database holds `t` with (1:10), (2:20) and (3:30).
async fn seeded(fixture: &WireFixture) -> WireSession {
    let mut session = fixture.connect().await;
    for sql in TABLE {
        session.rows(sql).await;
    }
    session
}

/// Parses with the declared types, describes the statement, binds text values
/// and executes, as a driver does.
async fn run(
    session: &mut WireSession,
    sql: &str,
    types: &[i32],
    values: &[Option<&str>],
) -> Frames {
    let values = values
        .iter()
        .map(|value| value.map(str::as_bytes))
        .collect::<Vec<_>>();
    session
        .exchange(vec![
            wire::parse_frame_with_types("", sql, types),
            wire::describe_statement_frame(""),
            wire::bind_frame_with_formats("", "", &[0], &values, &[]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await
}

/// The described parameter types of a statement that ran, or its error code.
fn outcome(frames: &Frames) -> Result<Vec<i32>, String> {
    if let Some(code) = wire::error_code(frames) {
        return Err(code);
    }
    Ok(frames
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map_or_else(Vec::new, |(_, payload)| {
            wire::parse_parameter_description(payload)
        }))
}

#[test]
fn should_fetch_the_rows_of_the_bound_value_given_a_cursor() {
    // Arrange
    let declared_types: [&[i32]; 2] = [&[], &[INT4]];

    // Act
    let (outcomes, fetched) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let mut outcomes = Vec::new();
        let mut fetched = Vec::new();
        for types in declared_types {
            session.rows("BEGIN").await;
            let declared = run(&mut session, DECLARE_FROM, types, &[Some("2")]).await;
            outcomes.push(outcome(&declared));
            // The cursor keeps its value while another statement gets its own.
            run(&mut session, "SELECT $1::int", &[], &[Some("3")]).await;
            fetched.push(session.rows("FETCH ALL FROM c").await);
            session.rows("COMMIT").await;
        }
        (outcomes, fetched)
    });

    // Assert
    assert_eq!(outcomes, [Ok(vec![INT4]), Ok(vec![INT4])]);
    assert_eq!(fetched, [text_rows("2:20 3:30"), text_rows("2:20 3:30")]);
}

#[test]
fn should_fetch_after_commit_given_a_held_cursor_with_a_bound_value() {
    // Arrange
    let declare = "DECLARE h CURSOR WITH HOLD FOR SELECT id, v FROM t WHERE id = $1";

    // Act
    let (declared, fetched) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let declared = outcome(&run(&mut session, declare, &[], &[Some("2")]).await);
        (declared, session.rows("FETCH ALL FROM h").await)
    });

    // Assert
    assert_eq!(declared, Ok(vec![INT4]));
    assert_eq!(fetched, text_rows("2:20"));
}

#[test]
fn should_keep_a_null_given_a_cursor_value_sent_as_null() {
    // Arrange
    let declare = "DECLARE c CURSOR FOR SELECT $1::int, $1 IS NULL";

    // Act
    let (declared, fetched) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows("BEGIN").await;
        let declared = outcome(&run(&mut session, declare, &[INT4], &[None]).await);
        (declared, session.rows("FETCH ALL FROM c").await)
    });

    // Assert
    assert_eq!(declared, Ok(vec![INT4]));
    assert_eq!(fetched, vec![vec![None, Some("t".to_owned())]]);
}

#[test]
fn should_describe_a_cursor_by_its_name_given_a_server_side_cursor_exchange() {
    // Arrange: what psycopg 3 sends for a named cursor.
    let declare = "DECLARE \"c1\" CURSOR FOR SELECT id, v FROM t WHERE id >= $1 ORDER BY id";

    // Act
    let (declared, described, fetched, closed) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows("BEGIN").await;
        let declared = run(&mut session, declare, &[INT2], &[Some("2")]).await;
        let describe = || vec![wire::describe_portal_frame("c1"), wire::sync_frame()];
        let described = session.exchange(describe()).await;
        let fetched = vec![
            session.rows("FETCH FORWARD 1 FROM \"c1\"").await,
            session.rows("FETCH FORWARD ALL FROM \"c1\"").await,
        ];
        session.rows("CLOSE \"c1\"").await;
        (
            declared,
            described,
            fetched,
            session.exchange(describe()).await,
        )
    });

    // Assert
    assert_eq!(wire::error_code(&declared), None);
    assert_eq!(wire::error_code(&described), None);
    assert_eq!(wire::row_description_names(&described), ["id", "v"]);
    assert_eq!(fetched, [text_rows("2:20"), text_rows("3:30")]);
    assert_eq!(wire::error_code(&closed).as_deref(), Some("34000"));
}

#[test]
fn should_use_the_new_value_given_a_prepared_cursor_run_again() {
    // Arrange
    let values = ["3", "2"];

    // Act
    let fetched = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows("BEGIN").await;
        session
            .exchange(vec![
                wire::parse_frame("declare_c", DECLARE_FROM),
                wire::sync_frame(),
            ])
            .await;
        let mut fetched: Vec<Rows> = Vec::new();
        for value in values {
            session
                .exchange(vec![
                    wire::bind_frame("", "declare_c", &[value]),
                    wire::execute_frame(""),
                    wire::sync_frame(),
                ])
                .await;
            fetched.push(session.rows("FETCH ALL FROM c").await);
            session.rows("CLOSE c").await;
        }
        fetched
    });

    // Assert
    assert_eq!(fetched, [text_rows("3:30"), text_rows("2:20 3:30")]);
}

#[test]
fn should_require_each_value_given_a_cursor_query_with_a_parameter() {
    // Arrange
    let values: [&[Option<&str>]; 2] = [&[], &[Some("1"), Some("2")]];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let mut outcomes = Vec::new();
        for values in values {
            session.rows("BEGIN").await;
            outcomes.push(outcome(&run(&mut session, DECLARE_FROM, &[], values).await));
            session.rows("ROLLBACK").await;
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, [Err("08P01".to_owned()), Err("08P01".to_owned())]);
}

#[test]
fn should_reject_an_unknown_column_at_parse_given_a_cursor_query() {
    // Arrange
    let declare = "DECLARE c CURSOR FOR SELECT nope FROM t WHERE id = $1";

    // Act
    let parsed = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows("BEGIN").await;
        session
            .exchange(vec![wire::parse_frame("", declare), wire::sync_frame()])
            .await
    });

    // Assert
    assert_eq!(wire::error_code(&parsed).as_deref(), Some("42703"));
}

#[test]
fn should_type_the_bounds_given_a_cursor_with_bound_limit_values() {
    // Arrange
    let declare = "DECLARE c CURSOR FOR SELECT id FROM t ORDER BY id LIMIT $1 OFFSET $2";

    // Act
    let (declared, fetched) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows("BEGIN").await;
        let declared = run(&mut session, declare, &[], &[Some("1"), Some("1")]).await;
        (outcome(&declared), session.rows("FETCH ALL FROM c").await)
    });

    // Assert
    assert_eq!(declared, Ok(vec![INT8, INT8]));
    assert_eq!(fetched, text_rows("2"));
}

#[test]
fn should_create_a_table_from_the_bound_values_given_create_table_as() {
    // Arrange
    let cases: [(&str, &[i32], Option<&str>); 5] = [
        ("cast_value AS SELECT $1::int AS n", &[], Some("7")),
        (
            "filtered AS SELECT id AS n FROM t WHERE id >= $1",
            &[],
            Some("2"),
        ),
        (
            "no_data AS SELECT $1::int AS n WITH NO DATA",
            &[],
            Some("1"),
        ),
        ("null_value AS SELECT $1::int AS n", &[INT4], None),
        ("text_value AS SELECT $1 AS n", &[TEXT], Some("hello")),
    ];
    let tables = [
        "cast_value",
        "filtered",
        "no_data",
        "null_value",
        "text_value",
    ];

    // Act
    let (outcomes, stored) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let mut outcomes = Vec::new();
        for (definition, types, value) in cases {
            let sql = format!("CREATE TABLE {definition}");
            outcomes.push(outcome(&run(&mut session, &sql, types, &[value]).await));
        }
        let mut stored = Vec::new();
        for table in tables {
            let sql = format!("SELECT n FROM {table} ORDER BY n");
            stored.push(session.rows(&sql).await);
        }
        (outcomes, stored)
    });

    // Assert
    assert_eq!(
        outcomes,
        [
            Ok(vec![INT4]),
            Ok(vec![INT4]),
            Ok(vec![INT4]),
            Ok(vec![INT4]),
            Ok(vec![TEXT]),
        ]
    );
    assert_eq!(
        stored,
        [
            text_rows("7"),
            text_rows("2 3"),
            Rows::new(),
            vec![vec![None]],
            text_rows("hello"),
        ]
    );
}

#[test]
fn should_explain_a_table_creation_given_a_bound_value() {
    // Arrange
    let explain = "EXPLAIN CREATE TABLE e AS SELECT id FROM t WHERE id = $1";

    // Act
    let explained = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        outcome(&run(&mut session, explain, &[], &[Some("1")]).await)
    });

    // Assert
    assert_eq!(explained, Ok(vec![INT4]));
}

#[test]
fn should_refuse_a_parameter_at_parse_given_a_materialized_view() {
    // Arrange
    let create = "CREATE MATERIALIZED VIEW mv AS SELECT $1::int AS n";

    // Act
    let parsed = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .exchange(vec![wire::parse_frame("", create), wire::sync_frame()])
            .await
    });

    // Assert
    assert_eq!(wire::error_code(&parsed).as_deref(), Some("0A000"));
}

#[test]
fn should_take_no_bound_value_given_execute_arguments() {
    // Arrange: PostgreSQL gives `EXECUTE` arguments no parameters.
    let execute = "EXECUTE p($1)";

    // Act
    let (untyped, typed) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session
            .rows("PREPARE p(int) AS SELECT id FROM t WHERE id = $1")
            .await;
        let untyped = outcome(&run(&mut session, execute, &[], &[Some("2")]).await);
        let typed = outcome(&run(&mut session, execute, &[INT4], &[Some("2")]).await);
        (untyped, typed)
    });

    // Assert
    assert_eq!(untyped, Err("08P01".to_owned()));
    assert_eq!(typed, Err("42P02".to_owned()));
}

#[test]
fn should_pass_the_bound_value_given_a_procedure_call() {
    // Arrange
    let call = "CALL setv($1)";

    // Act
    let (outcomes, held) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session
            .rows("CREATE PROCEDURE setv(x INT) AS \"UPDATE t SET v = $1 WHERE id = 1\"")
            .await;
        let read = "SELECT v FROM t WHERE id = 1";
        let mut outcomes = Vec::new();
        let mut held = Vec::new();
        for value in [Some("5"), None] {
            outcomes.push(outcome(&run(&mut session, call, &[], &[value]).await));
            held.push(session.rows(read).await);
        }
        (outcomes, held)
    });

    // Assert
    assert_eq!(outcomes, [Ok(vec![INT4]), Ok(vec![INT4])]);
    assert_eq!(held, [text_rows("5"), vec![vec![None]]]);
}

#[test]
fn should_use_the_given_value_given_an_embedded_cursor() {
    // Arrange
    let fixture = sql_fixture("utility-values-embedded", &TABLE);
    let declare = "DECLARE c CURSOR FOR SELECT v FROM t WHERE id = $1";

    // Act
    let fetched = fixture.execute("BEGIN").and_then(|_| {
        fixture
            .cassie
            .execute_sql(&fixture.session, declare, vec![Value::Int64(2)])?;
        fixture.execute("FETCH ALL FROM c")
    });

    // Assert
    assert_eq!(
        fetched.expect("cursor rows").rows(),
        [vec![Value::Int64(20)]]
    );
}

#[test]
fn should_compute_a_call_argument_from_the_bound_values() {
    // Arrange
    let cases: [(&str, &[Option<&str>]); 2] = [
        ("CALL setv($1 + 1)", &[Some("4")]),
        ("CALL setv($1 * 10)", &[Some("6")]),
    ];

    // Act
    let (outcomes, held) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session
            .rows("CREATE PROCEDURE setv(x INT) AS \"UPDATE t SET v = $1 WHERE id = 1\"")
            .await;
        let mut outcomes = Vec::new();
        let mut held = Vec::new();
        for (call, values) in cases {
            outcomes.push(outcome(&run(&mut session, call, &[], values).await));
            held.push(session.rows("SELECT v FROM t WHERE id = 1").await);
        }
        (outcomes, held)
    });

    // Assert
    assert_eq!(outcomes, [Ok(vec![INT4]), Ok(vec![INT4])]);
    assert_eq!(held, [text_rows("5"), text_rows("60")]);
}
