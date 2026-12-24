//! A write with an alias and parameters returns a subquery that reads the
//! written row by that alias. Expected values come from PostgreSQL 18.6.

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
