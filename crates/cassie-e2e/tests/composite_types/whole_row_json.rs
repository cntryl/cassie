//! A whole row as JSON has the column names of its relation, whatever kind of
//! relation that is.

use crate::support_pgwire::{data_rows, simple_query_frame};
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use crate::support_type_metadata_contract::run_cycles;
use cassie::types::Value;

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE buyers (id BIGINT PRIMARY KEY, name TEXT)",
            "CREATE TABLE sales (id BIGINT PRIMARY KEY, buyer BIGINT, total NUMERIC(10,2))",
            "CREATE TABLE notes (code TEXT, body TEXT)",
            "INSERT INTO buyers VALUES (1, 'Ann'), (2, NULL)",
            "INSERT INTO sales VALUES (1, 1, 10.5), (2, 1, 20)",
            "INSERT INTO notes VALUES ('x', 'y')",
        ],
    )
}

/// The first column as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| match &row[0] {
                Value::String(text) => text.clone(),
                Value::Null => "-".to_owned(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.to_string(),
    }
}

fn check<const N: usize>(fixture: &SqlFixture, cases: [(&str, &str); N]) {
    let answers = cases.map(|(sql, _)| answer(fixture, sql));
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_name_the_columns_of_a_derived_row() {
    // Arrange
    let fixture = fixture("whole-row-json-derived");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT row_to_json(t)::text FROM (SELECT id, name AS label FROM buyers ORDER BY id) t",
                r#"{"id":1,"label":"Ann"} {"id":2,"label":null}"#,
            ),
            (
                "SELECT to_jsonb(t)::text FROM (SELECT * FROM buyers WHERE id = 1) t",
                r#"{"id": 1, "name": "Ann"}"#,
            ),
            (
                "SELECT jsonb_agg(t ORDER BY t.id)::text FROM (SELECT id, name FROM buyers) t",
                r#"[{"id": 1, "name": "Ann"}, {"id": 2, "name": null}]"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT count(*), upper(max(name)) FROM buyers) t",
                r#"{"count":2,"upper":"ANN"}"#,
            ),
            (
                r#"SELECT row_to_json(t)::text FROM (SELECT id AS "buyerId", name AS "full name" FROM buyers WHERE id = 1) t"#,
                r#"{"buyerId":1,"full name":"Ann"}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT id FROM buyers UNION ALL SELECT 7 ORDER BY 1) t",
                r#"{"id":1} {"id":2} {"id":7}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (SELECT b.name, s.id AS sale FROM buyers b JOIN sales s ON s.buyer = b.id ORDER BY s.id) t",
                r#"{"name":"Ann","sale":1} {"name":"Ann","sale":2}"#,
            ),
            (
                "SELECT (t).label FROM (SELECT id, name AS label FROM buyers WHERE id = 1) t",
                "Ann",
            ),
            (
                "SELECT t::text FROM (SELECT id, name FROM buyers ORDER BY id) t",
                "(1,Ann) (2,)",
            ),
        ],
    );
}

#[test]
fn should_name_the_columns_of_other_kinds_of_relation() {
    // Arrange
    let fixture = fixture("whole-row-json-relations");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "WITH t AS (SELECT id, name FROM buyers) SELECT json_agg(t ORDER BY id)::text FROM t WHERE id = 1",
                r#"[{"id":1,"name":"Ann"}]"#,
            ),
            (
                "WITH t(a, b) AS (SELECT id, name FROM buyers) SELECT row_to_json(x)::text FROM t x WHERE a = 1",
                r#"{"a":1,"b":"Ann"}"#,
            ),
            (
                "SELECT row_to_json(t)::text FROM (VALUES (1, 'a'), (2, 'b')) t(num, txt)",
                r#"{"num":1,"txt":"a"} {"num":2,"txt":"b"}"#,
            ),
            (
                "SELECT json_agg(s ORDER BY s.id)::text FROM buyers b JOIN sales s ON s.buyer = b.id GROUP BY b.id",
                "[{\"id\":1,\"buyer\":1,\"total\":10.50}, \n {\"id\":2,\"buyer\":1,\"total\":20.00}]",
            ),
            (
                "SELECT row_to_json(sales)::text FROM buyers JOIN sales ON sales.buyer = buyers.id WHERE sales.id = 1",
                r#"{"id":1,"buyer":1,"total":10.50}"#,
            ),
            (
                "SELECT to_jsonb(n)::text FROM buyers b CROSS JOIN notes n WHERE b.id = 1",
                r#"{"body": "y", "code": "x"}"#,
            ),
            (
                "SELECT row_to_json(s)::text FROM buyers b LEFT JOIN sales s ON s.buyer = b.id AND s.id = 1 ORDER BY b.id",
                r#"{"id":1,"buyer":1,"total":10.50} -"#,
            ),
        ],
    );
}

#[test]
fn should_name_the_columns_of_a_row_in_a_subquery() {
    // Arrange
    let fixture = fixture("whole-row-json-subquery");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT (SELECT json_agg(s ORDER BY s.id)::text FROM sales s WHERE s.buyer = b.id AND s.id < 2) FROM buyers b ORDER BY b.id",
                r#"[{"id":1,"buyer":1,"total":10.50}] -"#,
            ),
            (
                "SELECT (SELECT json_agg(sales)::text FROM sales WHERE sales.buyer = buyers.id AND sales.id = 2) FROM buyers ORDER BY buyers.id",
                r#"[{"id":2,"buyer":1,"total":20.00}] -"#,
            ),
            (
                "SELECT (SELECT row_to_json(t)::text FROM (SELECT x.id, x.name FROM buyers x WHERE x.id = 1) t) FROM buyers",
                r#"{"id":1,"name":"Ann"} {"id":1,"name":"Ann"}"#,
            ),
            (
                "SELECT jsonb_build_object('id', b.id, 'sales', (SELECT jsonb_agg(t ORDER BY t.id) FROM (SELECT id, total FROM sales) t))::text FROM buyers b WHERE b.id = 2",
                r#"{"id": 2, "sales": [{"id": 1, "total": 10.50}, {"id": 2, "total": 20.00}]}"#,
            ),
        ],
    );
}

#[test]
fn should_prefer_a_column_to_a_relation_of_the_same_name() {
    // Arrange
    let fixture = fixture("whole-row-json-column");

    // Act
    // Assert
    check(
        &fixture,
        [
            (
                "SELECT name::text FROM buyers name WHERE name.id = 1",
                "Ann",
            ),
            (
                "WITH name AS (SELECT id, name FROM buyers) SELECT to_jsonb(name)::text FROM name WHERE id = 1",
                r#""Ann""#,
            ),
        ],
    );
}

#[test]
fn should_keep_every_column_of_a_derived_row_whose_names_repeat() {
    // Arrange
    let fixture = fixture("whole-row-json-repeated");
    for sql in [
        "CREATE TABLE p1 (k INT PRIMARY KEY, c INT)",
        "CREATE TABLE p2 (k INT PRIMARY KEY, c INT)",
        "CREATE TABLE p3 (k INT PRIMARY KEY, c INT)",
        "INSERT INTO p1 VALUES (1, 2)",
        "INSERT INTO p2 VALUES (2, 3)",
        "INSERT INTO p3 VALUES (3, 4)",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let plain = "p1 JOIN p2 ON p2.k = p1.c JOIN p3 ON p3.k = p2.c";
    let aliased = "p1 a JOIN p2 b ON b.k = a.c JOIN p3 d ON d.k = b.c";
    let comma = "p1, p2, p3 WHERE p2.k = p1.c AND p3.k = p2.c";
    let columns = "p1.k, p1.c, p2.k, p2.c, p3.k, p3.c";
    let row = r#"{"k":1,"c":2,"k":2,"c":3,"k":3,"c":4}"#;

    // Act
    let listed = answer(
        &fixture,
        &format!("SELECT row_to_json(q)::text FROM (SELECT {columns} FROM {plain}) q"),
    );
    let starred = [plain, aliased, comma].map(|from| {
        let derived = format!("FROM (SELECT * FROM {from}) q");
        [
            answer(&fixture, &format!("SELECT to_jsonb(q) ->> 'c' {derived}")),
            answer(&fixture, &format!("SELECT count(q)::text {derived}")),
            answer(
                &fixture,
                &format!("SELECT json_array_length(json_agg(q))::text {derived}"),
            ),
            answer(
                &fixture,
                &format!("WITH q AS (SELECT * FROM {from}) SELECT to_jsonb(q) ->> 'k' FROM q"),
            ),
        ]
    });

    // Assert
    assert_eq!(listed, row);
    for answers in starred {
        assert_eq!(answers, ["4", "1", "1", "3"]);
    }
}

#[test]
fn should_keep_the_declared_id_of_a_starred_join_with_a_table_without_one() {
    // Arrange
    let fixture = fixture("whole-row-json-one-id");
    for sql in [
        "CREATE TABLE orders (order_no INT PRIMARY KEY, user_id INT, note TEXT)",
        "CREATE TABLE users (id INT PRIMARY KEY, email TEXT)",
        "CREATE TABLE places (place_no INT PRIMARY KEY, city TEXT)",
        "INSERT INTO orders VALUES (1, 7, 'x')",
        "INSERT INTO users VALUES (7, 'ann')",
        "INSERT INTO places VALUES (1, 'Rome')",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let whole = r#"{"id": 7, "note": "x", "email": "ann", "user_id": 7, "order_no": 1}"#;
    let joins = [
        "orders JOIN users ON users.id = orders.user_id",
        "users JOIN orders ON users.id = orders.user_id",
        "orders LEFT JOIN users ON users.id = orders.user_id",
        "orders o JOIN users u ON u.id = o.user_id",
        "orders, users WHERE users.id = orders.user_id",
    ];
    let three = "orders JOIN users ON users.id = orders.user_id \
        JOIN places ON places.place_no = orders.order_no";

    // Act
    let rows = joins.map(|from| {
        [
            format!("SELECT to_jsonb(q)::text FROM (SELECT * FROM {from}) q"),
            format!("WITH q AS (SELECT * FROM {from}) SELECT to_jsonb(q)::text FROM q"),
            format!("SELECT to_jsonb(r)::text FROM (SELECT q.* FROM (SELECT * FROM {from}) q) r"),
        ]
        .map(|sql| answer(&fixture, &sql))
    });
    let of_three = answer(
        &fixture,
        &format!("SELECT to_jsonb(q)::text FROM (SELECT * FROM {three}) q"),
    );
    let starred = joins.map(|from| {
        let result = fixture
            .execute(&format!("SELECT q.* FROM (SELECT * FROM {from}) q"))
            .expect("expand the derived table");
        let id = result
            .columns()
            .iter()
            .position(|column| column.name == "id");
        (
            result.columns().len(),
            id.map(|id| result.rows()[0][id].clone()),
        )
    });

    // Assert
    for (from, rows) in joins.iter().zip(rows) {
        assert_eq!(rows, [whole; 3], "{from}");
    }
    assert_eq!(
        of_three,
        r#"{"id": 7, "city": "Rome", "note": "x", "email": "ann", "user_id": 7, "order_no": 1, "place_no": 1}"#
    );
    for (from, starred) in joins.iter().zip(starred) {
        assert_eq!(starred, (5, Some(Value::Int64(7))), "{from}");
    }
}

/// Every way to write a relation with the columns of `n1`, which has no `id`.
const WITHOUT_ID: [&str; 21] = [
    "n1",
    "n1 d",
    "(SELECT * FROM n1) d",
    "(SELECT * FROM n1 ORDER BY k LIMIT 5) d",
    "(SELECT DISTINCT * FROM n1) d",
    "(SELECT * FROM n1 UNION SELECT * FROM n1) d",
    "(SELECT * FROM n1 WHERE k = 1 UNION ALL SELECT * FROM n1 WHERE k = 2) d",
    "(SELECT n1.* FROM n1) d",
    "(SELECT * FROM n1 a) d",
    "(SELECT a.* FROM n1 a) d",
    "(SELECT e.* FROM (SELECT * FROM n1) e) d",
    "(SELECT e.* FROM (SELECT a.* FROM n1 a) e) d",
    "(SELECT * FROM n1 a JOIN n2 b ON b.z = a.k) d",
    "(WITH c AS (SELECT a.* FROM n1 a) SELECT * FROM c) d",
    "(SELECT k, u, note FROM n1) d",
    "(SELECT * FROM (SELECT * FROM n1) e) d",
    "(SELECT * FROM n1 JOIN n2 ON n2.z = n1.k) d",
    "(WITH c AS (SELECT * FROM n1) SELECT * FROM c) d",
    "(SELECT *, 1 AS one FROM n1) d",
    "n1_view",
    "c1",
];

#[test]
fn should_keep_the_declared_id_beside_every_form_of_a_relation_without_one() {
    // Arrange
    let fixture = fixture("whole-row-json-id-forms");
    for sql in [
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT, note TEXT)",
        "CREATE TABLE n2 (z INT PRIMARY KEY, extra TEXT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        "INSERT INTO n1 VALUES (1, 7, 'x')",
        "INSERT INTO n2 VALUES (1, 'e')",
        "INSERT INTO i1 VALUES (7, 'ann')",
        "CREATE VIEW n1_view AS SELECT k, u, note FROM n1",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let mut wrong = Vec::new();

    // Act
    for side in WITHOUT_ID {
        let name = side.rsplit(' ').next().expect("a name");
        for from in [
            format!("{side} JOIN i1 ON i1.id = {name}.u"),
            format!("i1 JOIN {side} ON i1.id = {name}.u"),
            format!("{side} JOIN i1 i ON i.id = {name}.u"),
            format!("i1 i JOIN {side} ON i.id = {name}.u"),
        ] {
            let with = "WITH c1 AS (SELECT * FROM n1)";
            for sql in [
                format!("{with} SELECT to_jsonb(q) ->> 'id' FROM (SELECT * FROM {from}) q"),
                format!("{with} SELECT to_jsonb(q) ->> 'email' FROM (SELECT * FROM {from}) q"),
                format!("{with}, q AS (SELECT * FROM {from}) SELECT to_jsonb(q) ->> 'id' FROM q"),
                format!("{with} SELECT to_jsonb(r) ->> 'id' FROM (SELECT q.* FROM (SELECT * FROM {from}) q) r"),
            ] {
                let expected = if sql.contains("'email'") { "ann" } else { "7" };
                let found = answer(&fixture, &sql);
                if found != expected {
                    wrong.push(format!("{found}: {sql}"));
                }
            }
        }
    }

    // Assert
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn should_keep_every_declared_id_beside_a_relation_without_one() {
    // Arrange
    let setup = [
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT, note TEXT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        "CREATE TABLE i2 (id INT PRIMARY KEY, u BIGINT, k INT)",
        "INSERT INTO n1 VALUES (1, 7, 'x')",
        "INSERT INTO i1 VALUES (7, 'ann')",
        "INSERT INTO i2 VALUES (3, 7, 1)",
    ];
    // Tables made over the wire have a database and a schema in their name.
    let mut statements = setup.map(str::to_owned).to_vec();
    for (first, d) in [
        ("n1", "n1"),
        ("n1 a", "a"),
        ("(SELECT * FROM n1) d", "d"),
        ("(SELECT a.* FROM n1 a) \"D\"", "\"D\""),
    ] {
        for (second, y) in [("i2", "i2"), ("i2 y", "y"), ("public.i2", "i2")] {
            for (third, i) in [("i1", "i1"), ("i1 i", "i"), ("public.i1", "i1")] {
                statements.push(format!(
                    "SELECT row_to_json(q) FROM (SELECT * FROM {first} \
                     JOIN {second} ON {y}.k = {d}.k JOIN {third} ON {i}.id = {d}.u) q"
                ));
            }
        }
    }
    let cycles = statements.iter().map(|sql| vec![simple_query_frame(sql)]);

    // Act
    let batches = run_cycles("whole-row-json-declared-ids", &[], cycles.collect());

    // Assert
    let row = r#"{"k":1,"u":7,"note":"x","id":3,"u":7,"k":1,"id":7,"email":"ann"}"#;
    let wrong = statements
        .iter()
        .zip(&batches)
        .skip(setup.len())
        .filter(|(_, frames)| data_rows(frames) != [[Some(row.to_owned())]])
        .map(|(sql, frames)| format!("{:?}: {sql}", data_rows(frames)))
        .collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn should_leave_the_identity_out_of_a_star_beside_a_derived_table() {
    // Arrange
    let fixture = fixture("whole-row-json-derived-star");
    for sql in [
        "CREATE TABLE n1 (k INT PRIMARY KEY, note TEXT)",
        "CREATE TABLE n2 (z INT PRIMARY KEY, extra TEXT)",
        "INSERT INTO n1 VALUES (1, 'x')",
        "INSERT INTO n2 VALUES (1, 'e')",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let result = fixture
        .execute("SELECT n1.* FROM (SELECT * FROM n2) d JOIN n1 ON n1.k = d.z")
        .expect("star of one side");

    // Assert
    let names = result.columns().iter().map(|column| column.name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["k", "note"]);
}

#[test]
fn should_leave_the_hidden_identity_of_a_cte_out_of_a_joined_row() {
    // Arrange
    let fixture = fixture("whole-row-json-cte-identity");
    for sql in [
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT, note TEXT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        "INSERT INTO n1 VALUES (1, 7, 'x')",
        "INSERT INTO i1 VALUES (7, 'ann')",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let sources = [
        "c1 JOIN i1 ON i1.id = c1.u",
        "i1 JOIN c1 ON i1.id = c1.u",
        "c1 JOIN i1 i ON i.id = c1.u",
        "c1 c JOIN i1 ON i1.id = c.u",
    ];

    // Act
    let rows = sources.map(|from| {
        let sql = format!(
            "WITH c1 AS (SELECT * FROM n1) \
             SELECT to_jsonb(q)::text FROM (SELECT * FROM {from}) q"
        );
        answer(&fixture, &sql)
    });

    // Assert
    let whole = r#"{"k": 1, "u": 7, "id": 7, "note": "x", "email": "ann"}"#;
    assert_eq!(rows, [whole; 4]);
}

#[test]
fn should_keep_view_names_but_keep_derived_column_alias_names_in_whole_row_json() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2147-whole-row-view-json-names",
        &[
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 100)",
            "CREATE VIEW vw AS SELECT id, v FROM src",
        ],
    );

    // Act
    let view = answer(
        &fixture,
        "SELECT to_jsonb(x)::text FROM vw x(a, b)",
    );
    let derived = answer(
        &fixture,
        "SELECT to_jsonb(x)::text FROM (SELECT id, v FROM src) x(a, b)",
    );

    // Assert
    assert!(view.contains("\"id\""), "{view}");
    assert!(view.contains("\"v\""), "{view}");
    assert!(!view.contains("\"a\""), "{view}");
    assert!(!view.contains("\"b\""), "{view}");
    assert!(derived.contains("\"a\""), "{derived}");
    assert!(derived.contains("\"b\""), "{derived}");
}
