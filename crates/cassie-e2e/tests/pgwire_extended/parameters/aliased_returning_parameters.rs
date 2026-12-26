//! A write with an alias and parameters returns a subquery that reads the
//! written row by that alias. Expected values come from PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 4] = [
    "CREATE TABLE t (u INT PRIMARY KEY, v INT)",
    "CREATE TABLE s (u INT, w INT)",
    "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO s VALUES (1, 100), (3, 30)",
];

async fn seed(session: &mut WireSession) {
    for statement in SETUP {
        session.rows(statement).await;
    }
}

fn row(values: &[&str]) -> Rows {
    vec![values
        .iter()
        .map(|value| Some((*value).to_owned()))
        .collect()]
}

struct DescribedStarWrite {
    error: Option<String>,
    parameters: Vec<i32>,
    columns: Vec<(String, i32)>,
    rows: Rows,
}

async fn describe_star_write(
    session: &mut WireSession,
    statement_name: &str,
    statement: &str,
    parameters: &[&str],
) -> DescribedStarWrite {
    let portal_name = format!("{statement_name}_portal");
    let frames = session
        .exchange(vec![
            wire::parse_frame(statement_name, statement),
            wire::describe_statement_frame(statement_name),
            wire::bind_frame(&portal_name, statement_name, parameters),
            wire::describe_portal_frame(&portal_name),
            wire::execute_frame(&portal_name),
            wire::sync_frame(),
        ])
        .await;
    let parameter_description = frames
        .iter()
        .find(|(tag, _)| *tag == b't')
        .expect("ParameterDescription");
    let row_description = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("RowDescription");
    let columns = wire::parse_row_description(&row_description.1);
    DescribedStarWrite {
        error: wire::error_code(&frames),
        parameters: wire::parse_parameter_description(&parameter_description.1),
        columns: columns
            .iter()
            .map(|column| (column.name.clone(), column.type_oid))
            .collect(),
        rows: wire::data_rows(&frames),
    }
}

fn assert_described_star_write(actual: &DescribedStarWrite, parameter_types: &[i32]) {
    assert_eq!(actual.error, None);
    assert_eq!(actual.parameters, parameter_types);
    assert_eq!(
        actual.columns,
        vec![
            ("id".to_owned(), 25),
            ("x".to_owned(), 25),
            ("y".to_owned(), 23),
        ]
    );
    assert_eq!(
        actual.rows,
        vec![vec![
            Some("a".to_owned()),
            Some("a".to_owned()),
            Some("3".to_owned()),
        ]]
    );
}

#[test]
fn should_return_a_correlated_subquery_for_a_parameter() {
    // Arrange
    let cases = [
        (
            "DELETE FROM t AS o WHERE o.u = $1 RETURNING o.v, (SELECT count(*) FROM s WHERE s.u = o.u)",
            vec!["3"],
            row(&["30", "1"]),
        ),
        (
            "UPDATE t AS o SET v = $1 WHERE o.u = $2 RETURNING o.*, (SELECT count(*) FROM s WHERE s.u = o.u)",
            vec!["5", "1"],
            row(&["1", "5", "1"]),
        ),
        (
            "UPDATE t AS o SET v = 1 WHERE o.u = $1 RETURNING o.v, (SELECT count(*) FROM s WHERE s.u = o.u AND s.w > $2)",
            vec!["1", "0"],
            row(&["1", "1"]),
        ),
    ];

    // Act
    let actual = cases.clone().map(|(sql, parameters, _)| {
        let bound = parameters.clone();
        let rows = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            session.extended_rows(sql, &bound).await
        });
        (sql, parameters, rows)
    });

    // Assert
    assert_eq!(actual, cases);
}

/// Refs #2455.
#[test]
fn should_describe_prepared_update_delete_returning_aliases() {
    // Arrange
    let cases = [
        (
            "UPDATE t SET v = $1 WHERE u = $2 RETURNING u AS id, v",
            vec!["5", "1"],
            vec![23, 23],
            row(&["1", "5"]),
        ),
        (
            "DELETE FROM t WHERE u = $1 RETURNING u AS id, v",
            vec!["3"],
            vec![23],
            row(&["3", "30"]),
        ),
    ];

    // Act
    let actual = cases.clone().map(|(sql, parameters, _, _)| {
        with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            let frames = session
                .exchange(vec![
                    wire::parse_frame("returning_aliases", sql),
                    wire::describe_statement_frame("returning_aliases"),
                    wire::bind_frame("returning_aliases_portal", "returning_aliases", &parameters),
                    wire::describe_portal_frame("returning_aliases_portal"),
                    wire::execute_frame("returning_aliases_portal"),
                    wire::sync_frame(),
                ])
                .await;
            let parameter_description = frames
                .iter()
                .find(|(tag, _)| *tag == b't')
                .expect("ParameterDescription");
            let row_description = frames
                .iter()
                .find(|(tag, _)| *tag == b'T')
                .expect("RowDescription");
            let columns = wire::parse_row_description(&row_description.1);
            (
                wire::parse_parameter_description(&parameter_description.1),
                columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<String>>(),
                columns
                    .iter()
                    .map(|column| column.type_oid)
                    .collect::<Vec<i32>>(),
                wire::data_rows(&frames),
            )
        })
    });

    // Assert
    for ((sql, _, types, rows), (described, names, output_types, returned)) in
        cases.iter().zip(actual)
    {
        assert_eq!(described, *types, "{sql}");
        assert_eq!(names, vec!["id".to_owned(), "v".to_owned()], "{sql}");
        assert_eq!(output_types, vec![23, 23], "{sql}");
        assert_eq!(returned, *rows, "{sql}");
    }
}

/// Refs #2455.
#[test]
fn should_describe_prepared_write_returning_id_alias_beside_star() {
    // Arrange
    let observed = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE alias_star (x TEXT, y INT)")
            .await;
        session
            .rows("INSERT INTO alias_star VALUES ('a', 1), ('b', 2)")
            .await;
        let update = describe_star_write(
            &mut session,
            "alias_star_update",
            "UPDATE alias_star SET y = $1 WHERE x = $2 RETURNING x AS id, *",
            &["3", "a"],
        )
        .await;
        let delete = describe_star_write(
            &mut session,
            "alias_star_delete",
            "DELETE FROM alias_star WHERE x = $1 RETURNING x AS id, *",
            &["a"],
        )
        .await;
        (update, delete)
    });

    // Act
    let (update, delete) = observed;

    // Assert
    assert_described_star_write(&update, &[23, 25]);
    assert_described_star_write(&delete, &[25]);
}
