//! An array that is assigned to a column of another type: each element is
//! converted as a single value of its type is (#2431, `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn arrays(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TYPE mood AS ENUM ('sad', 'so so')",
            "CREATE TABLE src (id INT PRIMARY KEY, i INT, f DOUBLE PRECISION, b BOOLEAN, \
             ch CHAR(5), e mood, tm TIME, ints INT[], floats FLOAT8[], nums NUMERIC[], \
             texts TEXT[], chars CHAR(5)[], moments TIMESTAMP(3)[], bigs BIGINT[])",
            "INSERT INTO src VALUES (1, 42, 0.1, TRUE, 'ab', 'so so', '23:59:59.5', \
             '{1,NULL,3}', '{1.5,2.5,-0.5}', '{1.50,2}', '{7,8}', '{ab,c}', \
             '{2026-01-02 03:04:05.678}', '{5000000000}')",
            "CREATE TABLE dst (id INT PRIMARY KEY, words TEXT[], whole INT[], exact NUMERIC[], \
             short VARCHAR(4)[], docs JSONB[], txt TEXT, extra INT)",
            "INSERT INTO dst (id) VALUES (1)",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

/// The text of `column` in the last row of `dst`, or the state of the error of
/// `write`.
fn stored(fixture: &SqlFixture, write: &str, column: &str) -> String {
    if let Err(error) = fixture.execute(write) {
        return format!("error {}", error.sql_state());
    }
    let query = format!("SELECT {column}::text FROM dst ORDER BY id DESC LIMIT 1");
    match &fixture.rows(&query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn should_convert_the_elements_of_an_array_for_its_column() {
    // Arrange
    let fixture = arrays("array-column-elements");
    let assignments = [
        ("words", "ARRAY[i]", "{42}"),
        ("words", "ARRAY[src.i, 7]", "{42,7}"),
        ("words", "ARRAY[b]", "{true}"),
        ("words", "ARRAY[e]", "{\"so so\"}"),
        ("words", "ARRAY[ch]", "{ab}"),
        ("words", "ARRAY[tm]", "{23:59:59.5}"),
        ("words", "ints", "{1,NULL,3}"),
        ("words", "chars", "{ab,c}"),
        ("words", "moments", "{\"2026-01-02 03:04:05.678\"}"),
        ("words", "ARRAY[ints, ints]", "{{1,NULL,3},{1,NULL,3}}"),
        ("words", "'{}'::int[]", "{}"),
        ("words", "ARRAY[NULL::int]", "{NULL}"),
        ("words", "ARRAY(SELECT z.i FROM src z)", "{42}"),
        ("exact", "ARRAY[i, f]", "{42,0.1}"),
        ("exact", "ints", "{1,NULL,3}"),
        ("whole", "floats", "{2,2,0}"),
        ("whole", "nums", "{2,2}"),
        ("short", "ints", "{1,NULL,3}"),
        ("txt", "moments", "{\"2026-01-02 03:04:05.678\"}"),
    ];

    // Act
    let found = assignments.map(|(column, value, _)| {
        let write = format!("UPDATE dst SET {column} = {value} FROM src WHERE src.id = dst.id");
        (column, value, stored(&fixture, &write, column))
    });

    // Assert
    let expected = assignments.map(|(column, value, text)| (column, value, text.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_convert_an_array_the_same_on_each_path() {
    // Arrange
    let fixture = arrays("array-column-paths");
    let paths = [
        "MERGE INTO dst USING src ON dst.id = src.id WHEN MATCHED THEN UPDATE SET {c} = {v}",
        "MERGE INTO dst USING src ON dst.id = src.id + 5 \
         WHEN NOT MATCHED THEN INSERT (id, {c}) VALUES (src.id + 1, {v})",
        "UPDATE dst SET {c} = q.v FROM (SELECT id, {v} AS v FROM src) q WHERE q.id = dst.id",
        "UPDATE dst SET ({c}, extra) = (SELECT {v}, 1 FROM src WHERE src.id = dst.id)",
        "UPDATE dst SET ({c}, extra) = (SELECT {v} AS v, 1 FROM src ORDER BY v LIMIT 1)",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src UNION SELECT 0, NULL",
        "INSERT INTO dst (id, {c}) VALUES (2, (SELECT {v} FROM src))",
        "INSERT INTO dst (id, {c}) SELECT id, {v} FROM src \
         ON CONFLICT (id) DO UPDATE SET {c} = excluded.{c}",
        "INSERT INTO dst (id) VALUES (1) ON CONFLICT (id) \
         DO UPDATE SET ({c}, extra) = (SELECT {v}, 1 FROM src)",
        "WITH q AS (SELECT id, {v} AS v FROM src) INSERT INTO dst (id, {c}) SELECT id + 1, v FROM q",
        "WITH q AS (UPDATE src SET f = 1 RETURNING id, {v} AS v) \
         INSERT INTO dst (id, {c}) SELECT id + 1, v FROM q",
    ];
    let assignments = [
        ("words", "ints", "{1,NULL,3}"),
        ("words", "ARRAY[ch]", "{ab}"),
        ("whole", "floats", "{2,2,0}"),
        ("exact", "ARRAY[i, 1.5::float8]", "{42,1.5}"),
        ("txt", "moments", "{\"2026-01-02 03:04:05.678\"}"),
    ];

    // Act
    let found = paths.map(|path| {
        assignments.map(|(column, value, _)| {
            for reset in ["DELETE FROM dst", "INSERT INTO dst (id) VALUES (1)"] {
                fixture.execute(reset).expect("reset the target");
            }
            let write = path.replace("{c}", column).replace("{v}", value);
            (path, value, stored(&fixture, &write, column))
        })
    });

    // Assert
    let expected =
        paths.map(|path| assignments.map(|(_, value, text)| (path, value, text.to_owned())));
    assert_eq!(found, expected);
}

#[test]
fn should_choose_the_rows_of_an_insert_before_their_arrays_are_converted() {
    // Arrange
    let fixture = sql_fixture(
        "array-column-order",
        &[
            "CREATE TABLE many (ints INT[], floats FLOAT8[])",
            "INSERT INTO many VALUES ('{100}', '{1.1}'), ('{9}', '{1.4}'), ('{10}', '{1.4}')",
            "CREATE TABLE sorted (words TEXT[])",
            "CREATE TABLE named (words TEXT[])",
            "CREATE TABLE distinct_rows (whole INT[])",
            "CREATE TABLE one (id INT PRIMARY KEY, words TEXT[], extra INT)",
            "INSERT INTO one VALUES (1, NULL, 0)",
        ],
    );

    // Act
    for write in [
        "INSERT INTO sorted SELECT ints FROM many ORDER BY 1 LIMIT 2",
        "INSERT INTO named SELECT ints AS v FROM many ORDER BY v DESC LIMIT 1",
        "INSERT INTO distinct_rows SELECT DISTINCT floats FROM many",
        "UPDATE one SET (words, extra) = (SELECT ints, 1 FROM many ORDER BY ints LIMIT 1)",
    ] {
        fixture.execute(write).expect("a valid write");
    }

    // Assert
    let texts = |query: &str| {
        fixture
            .rows(query)
            .into_iter()
            .map(|row| format!("{:?}", row[0]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts("SELECT words::text FROM sorted ORDER BY 1"),
        ["String(\"{10}\")", "String(\"{9}\")"]
    );
    assert_eq!(
        texts("SELECT words::text FROM named"),
        ["String(\"{100}\")"]
    );
    assert_eq!(
        texts("SELECT whole::text FROM distinct_rows"),
        ["String(\"{1}\")", "String(\"{1}\")"]
    );
    assert_eq!(texts("SELECT words::text FROM one"), ["String(\"{9}\")"]);
}

#[test]
fn should_refuse_an_array_whose_elements_do_not_fit_the_column() {
    // Arrange
    let fixture = arrays("array-column-refused");
    let refused = [
        ("whole", "texts", "error 42804"),
        ("exact", "texts", "error 42804"),
        ("docs", "ARRAY[e]", "error 42804"),
        ("docs", "ARRAY[tm]", "error 42804"),
        ("docs", "moments", "error 42804"),
        ("whole", "bigs", "error 22003"),
        ("short", "bigs", "error 22001"),
    ];
    let paths = [
        "UPDATE dst SET {c} = {v} FROM src WHERE src.id = dst.id",
        "MERGE INTO dst USING src ON dst.id = src.id WHEN MATCHED THEN UPDATE SET {c} = {v}",
        "UPDATE dst SET ({c}, extra) = (SELECT {v}, 1 FROM src WHERE src.id = dst.id)",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src",
    ];

    // Act
    let found = paths.map(|path| {
        refused.map(|(column, value, _)| {
            let write = path.replace("{c}", column).replace("{v}", value);
            (path, value, stored(&fixture, &write, column))
        })
    });

    // Assert
    let expected =
        paths.map(|path| refused.map(|(_, value, state)| (path, value, state.to_owned())));
    assert_eq!(found, expected);
    assert_eq!(fixture.rows("SELECT id FROM dst").len(), 1);
}

/// A table for arrays from sources whose types only the query tells.
const RECEIVER: [&str; 1] = [
    "CREATE TABLE f_w (n INT PRIMARY KEY, k INT, ia INT[], na NUMERIC[], ja JSONB[], da DATE[])",
];

/// The text of `column` that `write` stores for a table with one row, or the
/// state of its error.
fn received(fixture: &SqlFixture, write: &str, column: &str) -> String {
    for sql in ["DELETE FROM f_w", "INSERT INTO f_w (n) VALUES (1)"] {
        fixture.execute(sql).expect("start with one row");
    }
    if let Err(error) = fixture.execute(write) {
        return format!("error {}", error.sql_state());
    }
    let query = format!("SELECT {column}::text FROM f_w ORDER BY n DESC LIMIT 1");
    match &fixture.rows(&query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn should_type_an_array_by_the_query_of_its_source() {
    // Arrange
    let fixture = sql_fixture("array-column-derived", &RECEIVER);
    let sources = [
        "SELECT 1 AS k, max(x) AS x, array_agg(x) AS v FROM unnest(ARRAY[1, 2]) x",
        "SELECT 1 AS k, max(g) AS x, array_agg(g) AS v FROM generate_series(1, 2) g",
        "SELECT 1 AS k, max(x) AS x, array_agg(x) AS v FROM (VALUES (1), (2)) t(x)",
    ];
    let writes = [
        "UPDATE f_w SET ia = {e} FROM ({s}) q WHERE q.k = f_w.n",
        "WITH q AS ({s}) UPDATE f_w SET ia = {e} FROM q WHERE q.k = f_w.n",
        "UPDATE f_w SET ia = {e} FROM (SELECT 1 AS one) z, LATERAL ({s}) q WHERE z.one = f_w.n",
        "MERGE INTO f_w USING ({s}) q ON q.k = f_w.n WHEN MATCHED THEN UPDATE SET ia = {e}",
        "MERGE INTO f_w USING ({s}) q ON q.k = f_w.n + 1 \
         WHEN NOT MATCHED THEN INSERT (n, ia) VALUES (9, {e})",
        "UPDATE f_w SET (ia, k) = (SELECT {e}, 3 FROM ({s}) q)",
        "INSERT INTO f_w (n, ia) SELECT 9, {e} FROM ({s}) q",
    ];
    let arrays = [
        ("q.v", "{1,2}"),
        ("ARRAY[q.x]", "{2}"),
        ("ARRAY[q.x, 7]", "{2,7}"),
    ];

    // Act
    let mut wrong = Vec::new();
    for write in writes {
        for source in sources {
            for (array, expected) in arrays {
                let sql = write.replace("{e}", array).replace("{s}", source);
                let found = received(&fixture, &sql, "ia");
                if found != expected {
                    wrong.push(format!("{sql}: {found}"));
                }
            }
        }
    }

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_store_an_array_of_a_parameter_that_a_source_selects() {
    // Arrange
    let fixture = sql_fixture("array-column-parameters", &RECEIVER);
    let values = [
        ("INT", "ia", "5", "{5}"),
        ("NUMERIC", "na", "5.50", "{5.50}"),
        ("JSONB", "ja", "{\"a\": 1}", "{\"{\\\"a\\\": 1}\"}"),
        ("DATE", "da", "2026-01-02", "{2026-01-02}"),
    ];
    let writes = [
        "UPDATE f_w SET {c} = q.v FROM (SELECT 1 AS k, ARRAY[$1] AS v) q WHERE q.k = f_w.n",
        "UPDATE f_w SET {c} = ARRAY[q.x] FROM (SELECT 1 AS k, $1 AS x) q WHERE q.k = f_w.n",
        "WITH q AS (SELECT 1 AS k, ARRAY[$1] AS v) UPDATE f_w SET {c} = q.v FROM q \
         WHERE q.k = f_w.n",
        "UPDATE f_w SET {c} = q.v FROM (SELECT 1 AS one) z, LATERAL (SELECT ARRAY[$1] AS v) q \
         WHERE z.one = f_w.n",
        "MERGE INTO f_w USING (SELECT 1 AS k, ARRAY[$1] AS v) q ON q.k = f_w.n \
         WHEN MATCHED THEN UPDATE SET {c} = q.v",
        "MERGE INTO f_w USING (SELECT 1 AS k, ARRAY[$1] AS v) q ON q.k = f_w.n + 1 \
         WHEN NOT MATCHED THEN INSERT (n, {c}) VALUES (9, q.v)",
        "INSERT INTO f_w (n, {c}) SELECT 9, q.v FROM (SELECT (SELECT ARRAY[$1]) AS v) q",
        "INSERT INTO f_w (n, {c}) SELECT 9, ARRAY[ARRAY[$1]]",
        "UPDATE f_w SET ({c}, k) = (SELECT ARRAY[$1], 3)",
    ];

    // Act
    let mut wrong = Vec::new();
    for (index, write) in writes.iter().enumerate() {
        for (kind, column, value, expected) in values {
            let name = format!("p{index}_{column}");
            let sql = format!("PREPARE {name}({kind}) AS {}", write.replace("{c}", column));
            let found = match fixture.execute(&sql) {
                Ok(_) => received(&fixture, &format!("EXECUTE {name}('{value}')"), column),
                Err(error) => format!("error {}", error.sql_state()),
            };
            let expected = if write.contains("ARRAY[ARRAY[") {
                format!("{{{expected}}}")
            } else {
                expected.to_owned()
            };
            if found != expected {
                wrong.push(format!("{sql}: {found}"));
            }
        }
    }

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_keep_the_type_of_a_subquery_in_an_array_of_a_writing_with_query() {
    // Arrange
    let queries = [
        "INSERT INTO l (n, ia) SELECT 1, ARRAY[(SELECT 5)] RETURNING n, ia AS v",
        "INSERT INTO l (n, ia) VALUES (1, ARRAY[(SELECT 5)]) RETURNING n, ia AS v",
        "UPDATE l SET n = 1 RETURNING n, ARRAY[(SELECT 5)] AS v",
        "DELETE FROM l RETURNING 1 AS n, ARRAY[(SELECT 5)] AS v",
    ];
    let writes = [
        "UPDATE w SET ia = q.v FROM q WHERE w.n = q.n",
        "MERGE INTO w USING q ON w.n = q.n WHEN MATCHED THEN UPDATE SET ia = q.v",
        "INSERT INTO w (n, ia) SELECT q.n + 1, q.v FROM q",
    ];

    // Act
    let found = queries.map(|query| {
        writes.map(|write| {
            let fixture = sql_fixture(
                "array-writing-query",
                &[
                    "CREATE TABLE w (n INT PRIMARY KEY, ia INT[])",
                    "INSERT INTO w VALUES (1, '{7}')",
                    "CREATE TABLE l (n INT, ia INT[])",
                    "INSERT INTO l (n) VALUES (3)",
                ],
            );
            let written = fixture.execute(&format!("WITH q AS ({query}) {write}"));
            let held = fixture.rows("SELECT ia::text FROM w ORDER BY n DESC LIMIT 1");
            (query, write, written.err().map(|e| e.to_string()), held)
        })
    });

    // Assert
    let expected = queries.map(|query| {
        writes.map(|write| {
            let held = vec![vec![Value::String("{5}".to_owned())]];
            (query, write, None, held)
        })
    });
    assert_eq!(found, expected);
}

#[test]
fn should_keep_the_fraction_of_a_subquery_in_an_array_of_a_writing_with_query() {
    // Arrange
    let queries = [
        "INSERT INTO l (n, na) SELECT 1, ARRAY[(SELECT 2.5), 1]",
        "INSERT INTO l (n, na) VALUES (1, ARRAY[(SELECT 2.5), 1])",
        "INSERT INTO l (n, na) SELECT 1, ARRAY[(SELECT 2.5), 1] UNION ALL SELECT 2, NULL",
        "UPDATE l SET n = 1, na = ARRAY[(SELECT 2.5), 1]",
    ];

    // Act
    let found = queries.map(|query| {
        let fixture = sql_fixture(
            "array-writing-fraction",
            &[
                "CREATE TABLE w (n INT PRIMARY KEY, na NUMERIC(8,2)[])",
                "INSERT INTO w VALUES (1, NULL)",
                "CREATE TABLE l (n INT, na NUMERIC(8,2)[])",
                "INSERT INTO l (n) VALUES (3)",
            ],
        );
        let write = format!(
            "WITH q AS ({query} RETURNING n, na) UPDATE w SET na = q.na FROM q WHERE w.n = q.n"
        );
        let written = fixture.execute(&write).err().map(|e| e.to_string());
        (query, written, fixture.rows("SELECT na::text FROM w"))
    });

    // Assert
    let stored = vec![vec![Value::String("{2.50,1.00}".to_owned())]];
    assert_eq!(found, queries.map(|query| (query, None, stored.clone())));
}
