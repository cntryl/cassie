//! Answers that the read-path work of open issues has to keep, and the row
//! visits that it has to remove.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2005. `nextval` in the filter counts the rows that the window visits;
/// `PostgreSQL` visits each of the eight rows once.
#[test]
fn should_visit_each_row_once_for_a_running_aggregate() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w (id INT PRIMARY KEY, g INT, n INT)",
        "INSERT INTO w VALUES (1,1,1),(2,1,2),(3,2,3),(4,2,4),(5,3,5),(6,3,6),(7,4,7),(8,4,8)",
    ]);
    let frames = [
        ("ORDER BY id", "120"),
        ("ORDER BY id ROWS UNBOUNDED PRECEDING", "120"),
        ("ORDER BY id RANGE UNBOUNDED PRECEDING", "120"),
        ("ORDER BY id GROUPS UNBOUNDED PRECEDING", "120"),
        ("ORDER BY g", "140"),
    ];

    // Act
    let mut differences = String::new();
    for (index, (frame, total)) in frames.iter().enumerate() {
        differences += &database.differences(&[
            sql(&format!("CREATE SEQUENCE visits{index}")).succeeds(),
            sql(&format!(
                "SELECT sum(x) FROM (SELECT sum(n) FILTER (WHERE nextval('visits{index}') > 0) \
                 OVER ({frame}) AS x FROM w) s"
            ))
            .returns(&[*total]),
            sql(&format!("SELECT currval('visits{index}')")).returns(&["8"]),
        ]);
    }

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2005.
#[test]
fn should_keep_all_peers_in_a_running_total_over_partitions_as_well_as_null_keys() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY, part INT, k INT, n NUMERIC)",
        "INSERT INTO p VALUES (1,1,1,1.5),(2,1,1,2),(3,1,NULL,4),(4,1,NULL,8),(5,1,2,16),\
         (6,2,NULL,NULL),(7,2,3,32)",
    ]);
    let script = [
        sql(
            "SELECT id, sum(n) OVER (PARTITION BY part ORDER BY k DESC NULLS FIRST), \
             count(n) OVER (PARTITION BY part ORDER BY k GROUPS UNBOUNDED PRECEDING) \
             FROM p ORDER BY id",
        )
        .returns(&[
            "1|31.5|2", "2|31.5|2", "3|12|5", "4|12|5", "5|28|3", "6|NULL|1", "7|32|1",
        ]),
        sql("SELECT sum(x) OVER (ORDER BY x) AS total \
             FROM (VALUES (9223372036854775807), (1)) v(x) ORDER BY total")
        .returns(&["1", "9223372036854775808"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2005. The answers are those of `PostgreSQL`.
#[test]
fn should_accumulate_aggregates_over_all_three_window_frame_modes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY, part INT, k INT, n NUMERIC, t TEXT)",
        "INSERT INTO p VALUES (1,1,1,1.5,'c'),(2,1,1,2,'b'),(3,1,NULL,4,'z'),(4,1,NULL,8,'a'),\
         (5,1,2,16,NULL),(6,2,NULL,NULL,'q'),(7,2,3,32,'m')",
    ]);
    let script = [
        sql(
            "SELECT id, min(t) OVER w, max(n) OVER w, count(*) OVER w FROM p \
             WINDOW w AS (PARTITION BY part ORDER BY k RANGE UNBOUNDED PRECEDING) ORDER BY id",
        )
        .returns(&[
            "1|b|2|2", "2|b|2|2", "3|a|16|5", "4|a|16|5", "5|b|16|3", "6|m|32|2", "7|m|32|1",
        ]),
        sql(
            "SELECT id, sum(n) OVER w, string_agg(t, ',') OVER w FROM p \
             WINDOW w AS (PARTITION BY part ORDER BY k DESC NULLS FIRST, id \
             ROWS UNBOUNDED PRECEDING) ORDER BY id",
        )
        .returns(&[
            "1|29.5|z,a,c",
            "2|31.5|z,a,c,b",
            "3|4|z",
            "4|12|z,a",
            "5|28|z,a",
            "6|NULL|q",
            "7|32|q,m",
        ]),
        sql(
            "SELECT id, count(n) OVER w, bool_or(k = 2) OVER w::text, sum(n) OVER w FROM p \
             WINDOW w AS (PARTITION BY part ORDER BY k NULLS FIRST GROUPS UNBOUNDED PRECEDING) \
             ORDER BY id",
        )
        .returns(&[
            "1|4|false|15.5",
            "2|4|false|15.5",
            "3|2|NULL|12",
            "4|2|NULL|12",
            "5|5|true|31.5",
            "6|0|NULL|NULL",
            "7|1|false|32",
        ]),
        sql("SELECT sum(n) OVER (PARTITION BY part ORDER BY k) FROM p WHERE id > 100")
            .returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

fn orders() -> Database {
    Database::with(&[
        "CREATE TABLE o (id INT PRIMARY KEY, tenant INT NOT NULL, status TEXT)",
        "INSERT INTO o VALUES (1,99,'open'),(2,99,'closed'),(3,7,'open'),(4,99,NULL)",
    ])
}

/// Refs #1859.
#[test]
fn should_answer_a_key_lookup_with_further_conditions_like_a_scan() {
    // Arrange
    let mut database = orders();
    let lookup = "SELECT id FROM o WHERE status = 'open' AND tenant = 99 AND id = ";
    let script = [
        sql(&format!("{lookup}1")).returns(&["1"]),
        sql(&format!("{lookup}5")).returns_nothing(),
        sql(&format!("{lookup}3")).returns_nothing(),
        sql(&format!("{lookup}2")).returns_nothing(),
        sql(&format!("{lookup}4")).returns_nothing(),
        sql(&format!("{lookup}NULL")).returns_nothing(),
        sql(&format!("{lookup}1 AND id = 2")).returns_nothing(),
        sql("SELECT id FROM o WHERE tenant = $1 AND id = $2 AND status = $3")
            .bind(&["99", "1", "open"])
            .returns(&["1"]),
        sql("SELECT id FROM o WHERE tenant = $1 AND id = $2 AND status = $3")
            .bind(&["7", "1", "open"])
            .returns_nothing(),
        sql("INSERT INTO o VALUES (5,99,'open')").completes("INSERT 0 1"),
        sql(&format!("{lookup}5")).returns(&["5"]),
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE o SET status = 'closed' WHERE id = 5").completes("UPDATE 1"),
        sql(&format!("{lookup}5")).returns_nothing(),
        on("b", &format!("{lookup}5")).returns(&["5"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql(&format!("{lookup}5")).returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1861.
#[test]
fn should_show_a_checkpoint_as_well_as_its_order_together_from_another_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE o (id INT PRIMARY KEY, tenant INT NOT NULL, payload TEXT)",
        "CREATE TABLE checkpoint (tenant INT PRIMARY KEY, last_event INT NOT NULL)",
        "INSERT INTO checkpoint VALUES (99,0)",
        "INSERT INTO o VALUES (200002,7,'other-tenant')",
    ]);
    let read = "SELECT c.last_event, o.id, o.payload FROM checkpoint c LEFT JOIN o \
                ON c.tenant = o.tenant AND o.id = 200001 WHERE c.tenant = 99";
    let insert = "INSERT INTO o VALUES (200001,99,'event-1')";
    let advance = "UPDATE checkpoint SET last_event = 1 WHERE tenant = 99 AND last_event = 0";
    let script = [
        on("b", read).returns(&["0|NULL|NULL"]),
        sql("BEGIN").completes("BEGIN"),
        sql(insert).completes("INSERT 0 1"),
        sql(advance).completes("UPDATE 1"),
        sql(read).returns(&["1|200001|event-1"]),
        on("b", read).returns(&["0|NULL|NULL"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        on("b", read).returns(&["0|NULL|NULL"]),
        on("old", "BEGIN ISOLATION LEVEL REPEATABLE READ").completes("BEGIN"),
        on("old", read).returns(&["0|NULL|NULL"]),
        sql("BEGIN").completes("BEGIN"),
        sql(insert).completes("INSERT 0 1"),
        sql(advance).completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        on("b", read).returns(&["1|200001|event-1"]),
        on("old", read).returns(&["0|NULL|NULL"]),
        on("old", "COMMIT").completes("COMMIT"),
        sql(
            "SELECT c.last_event, o.id FROM (VALUES (99), (99), (NULL)) v(tenant) \
             LEFT JOIN checkpoint c ON c.tenant = v.tenant \
             LEFT JOIN o ON o.tenant = c.tenant AND o.id = 200002 ORDER BY 1",
        )
        .returns(&["1|NULL", "1|NULL", "NULL|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2034.
#[test]
fn should_keep_the_order_of_a_body_as_well_as_an_outer_filter() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE v (id INT PRIMARY KEY, grp INT, n INT)",
        "INSERT INTO v VALUES (1,1,10),(2,1,20),(3,2,30),(4,2,40)",
        "CREATE VIEW first_two AS SELECT * FROM v ORDER BY id LIMIT 2",
        "CREATE VIEW first_of_group AS SELECT DISTINCT ON (grp) * FROM v ORDER BY grp, id",
        "CREATE VIEW ranked AS SELECT id, row_number() OVER (ORDER BY id) AS place FROM v",
        "CREATE VIEW totals AS SELECT grp, sum(n) AS total FROM v GROUP BY grp",
    ]);
    let script = [
        sql("SELECT id FROM first_two WHERE id > 1").returns(&["2"]),
        sql("SELECT id FROM first_of_group WHERE id = 2").returns_nothing(),
        sql("SELECT place FROM ranked WHERE id = 3").returns(&["3"]),
        sql("SELECT grp, total FROM totals WHERE total > 30").returns(&["2|70"]),
        sql(
            "WITH c AS MATERIALIZED (SELECT id, 10 / (id - 1) AS q FROM v) \
             SELECT id FROM c WHERE id = 2",
        )
        .fails("22012"),
        sql("CREATE SEQUENCE body_calls").succeeds(),
        sql("SELECT id, c FROM (SELECT id, nextval('body_calls') AS c FROM v) d WHERE c = 3")
            .returns(&["3|3"]),
        sql("SELECT currval('body_calls')").returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2039, #2006. The answers are those of `PostgreSQL` 19.
#[test]
fn should_compare_expressions_as_well_as_lateral_keys_like_sql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE l (id INT PRIMARY KEY, c CHAR(5), t TEXT, f DOUBLE PRECISION, n NUMERIC)",
        "CREATE TABLE r (id INT PRIMARY KEY, c CHAR(3), t TEXT, f DOUBLE PRECISION, n NUMERIC)",
        "INSERT INTO l VALUES (1,'a','a','NaN',1.0),(2,'a ','a ','0',1.00),(3,'B','B','-0','NaN')",
        "INSERT INTO r VALUES (1,'a','a','NaN',1.000),(2,'b','a ','-0',1e2),(3,NULL,'b','0','NaN')",
    ]);
    let script = [
        sql(
            "SELECT l.id, r.id FROM l JOIN r ON coalesce(l.c, 'z') = coalesce(r.c, 'z') \
             ORDER BY 1, 2",
        )
        .returns(&["1|1", "2|1"]),
        sql("SELECT l.id, r.id FROM l JOIN r ON lower(l.t) = lower(r.t) ORDER BY 1, 2")
            .returns(&["1|1", "2|2", "3|3"]),
        sql("SELECT l.id, r.id FROM l JOIN r ON l.f + 0 = r.f + 0 ORDER BY 1, 2")
            .returns(&["1|1", "2|2", "2|3", "3|2", "3|3"]),
        sql("SELECT l.id, r.id FROM l JOIN r ON l.n * 1 = r.n * 1.000 ORDER BY 1, 2")
            .returns(&["1|1", "2|1", "3|3"]),
        sql(
            "SELECT l.id, r.id FROM l LEFT JOIN r ON l.id % 2 = r.id % 3 AND r.id > 1 \
             ORDER BY 1, 2",
        )
        .returns(&["1|NULL", "2|3", "3|NULL"]),
        sql("SELECT l.id, r.id FROM l FULL JOIN r ON lower(l.t) = upper(r.t) ORDER BY 1, 2")
            .returns(&["1|NULL", "2|NULL", "3|NULL", "NULL|1", "NULL|2", "NULL|3"]),
        sql("SELECT l.id, r.id FROM l JOIN r ON 1 / (l.id - 2) = r.id + 0").fails("22012"),
        sql("SELECT l.id, x.id FROM l LEFT JOIN LATERAL \
             (SELECT r.id FROM r WHERE r.id > l.id ORDER BY r.id LIMIT 1) x ON true ORDER BY 1")
        .returns(&["1|2", "2|3", "3|NULL"]),
        sql(
            "SELECT l.id, x.id FROM l, LATERAL (SELECT r.id FROM r WHERE r.f = l.f) x \
             ORDER BY 1, 2",
        )
        .returns(&["1|1", "2|2", "2|3", "3|2", "3|3"]),
        sql(
            "SELECT l.id, x.c FROM l, LATERAL (SELECT count(*) AS c FROM r WHERE r.n = l.n) x \
             ORDER BY 1",
        )
        .returns(&["1|1", "2|1", "3|1"]),
        sql(
            "SELECT l.id, x.v FROM l, LATERAL (SELECT k.t AS v FROM l k WHERE k.id = l.id) x \
             ORDER BY 1",
        )
        .returns(&["1|a", "2|a ", "3|B"]),
        sql(
            "SELECT l.id, x.v FROM l, LATERAL (SELECT k.id AS v FROM l k WHERE k.id = l.id + 1) x \
             ORDER BY 1",
        )
        .returns(&["1|2", "2|3"]),
        sql("CREATE SEQUENCE calls").succeeds(),
        sql("SELECT l.id, x.v FROM l, \
             LATERAL (SELECT nextval('calls') AS v FROM r WHERE r.id = l.id) x ORDER BY 1")
        .returns(&["1|1", "2|2", "3|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2054. Zones and patterns that come from a column apply row by row.
#[test]
fn should_apply_the_time_zone_as_well_as_pattern_of_each_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE z (id INT PRIMARY KEY, zone TEXT, pat TEXT, name TEXT, at TIMESTAMPTZ)",
        "INSERT INTO z VALUES (1,'America/New_York','^a','abc','2026-07-01 02:00+00'),\
         (2,'Asia/Tokyo','^b','abc','2026-07-01 20:00+00'),\
         (3,'UTC','c$','abc','2026-07-01 12:00+00'),\
         (4,'America/New_York','^a','xyz','2026-01-01 02:00+00')",
        "CREATE DOMAIN code AS TEXT CHECK (VALUE ~ '^[a-z]+$')",
        "CREATE TABLE coded (c code)",
    ]);
    let script = [
        sql("SELECT id, (at AT TIME ZONE zone)::text, \
             (date_trunc('day', at, zone) AT TIME ZONE 'UTC')::text FROM z ORDER BY id")
        .returns(&[
            "1|2026-06-30 22:00:00|2026-06-30 04:00:00",
            "2|2026-07-02 05:00:00|2026-07-01 15:00:00",
            "3|2026-07-01 12:00:00|2026-07-01 00:00:00",
            "4|2025-12-31 21:00:00|2025-12-31 05:00:00",
        ]),
        sql("SELECT id FROM z WHERE name ~ pat ORDER BY id").returns(&["1", "3"]),
        sql(
            "SELECT id FROM z WHERE name ~ '^a' AND at AT TIME ZONE 'Asia/Tokyo' > \
             TIMESTAMP '2026-07-01 12:00' ORDER BY id",
        )
        .returns(&["2", "3"]),
        sql("INSERT INTO coded VALUES ('ab'), ('cd')").completes("INSERT 0 2"),
        sql("INSERT INTO coded VALUES ('ef'), ('G')").fails("23514"),
        sql("SELECT c FROM coded ORDER BY c").returns(&["ab", "cd"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2055.
#[test]
fn should_answer_a_long_filter_without_evaluating_its_dead_branches() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (id INT PRIMARY KEY, n INT)",
        "INSERT INTO f VALUES (1,0),(2,2),(3,3),(4,NULL)",
    ]);
    let any = (0..100)
        .map(|term| format!("id + 1000 = {}", term + 1003))
        .collect::<Vec<_>>()
        .join(" OR ");
    let all = (0..100)
        .map(|term| format!("id <> {}", term + 100))
        .collect::<Vec<_>>()
        .join(" AND ");
    let script = [
        sql(&format!("SELECT id FROM f WHERE {any} ORDER BY id")).returns(&["3", "4"]),
        sql(&format!(
            "SELECT id FROM f WHERE {all} AND id IN (2, 3) ORDER BY id"
        ))
        .returns(&["2", "3"]),
        sql(&format!(
            "SELECT id FROM f WHERE false AND {all} AND 1 / 0 = 1"
        ))
        .returns_nothing(),
        sql(&format!(
            "SELECT id FROM f WHERE (true OR 1 / 0 = 1) AND {all} AND id = 2"
        ))
        .returns(&["2"]),
        sql(&format!("SELECT id FROM f WHERE {all} AND 10 / n > 1")).fails("22012"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1867. A shared scan with no rows, and with exactly one page of 256.
#[test]
fn should_scan_an_empty_table_as_well_as_exactly_one_full_page() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE s (id INT PRIMARY KEY, n INT)"]);
    let totals = "SELECT count(*), sum(id), min(id), max(id) FROM s";
    let script = [
        sql(totals).returns(&["0|NULL|NULL|NULL"]),
        sql("SELECT id FROM s ORDER BY n").returns_nothing(),
        sql("INSERT INTO s SELECT x, 256 - x FROM generate_series(1, 256) g(x)")
            .completes("INSERT 0 256"),
        sql(totals).returns(&["256|32896|1|256"]),
        sql("SELECT id FROM s ORDER BY n LIMIT 2 OFFSET 254").returns(&["2", "1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1867. Staged changes on both sides of the page boundary.
#[test]
fn should_scan_staged_changes_across_a_page_boundary() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id INT PRIMARY KEY, n INT)",
        "INSERT INTO s SELECT x, x FROM generate_series(1, 300) g(x)",
    ]);
    let totals = "SELECT count(*), sum(n), min(id), max(id) FROM s";
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DELETE FROM s WHERE id IN (255, 256, 257)").completes("DELETE 3"),
        sql("UPDATE s SET n = 0 WHERE id IN (254, 258)").completes("UPDATE 2"),
        sql("INSERT INTO s VALUES (301, 1), (302, NULL)").completes("INSERT 0 2"),
        sql(totals).returns(&["299|43871|1|302"]),
        sql("SELECT id, n FROM s WHERE id BETWEEN 253 AND 259 ORDER BY id")
            .returns(&["253|253", "254|0", "258|0", "259|259"]),
        on("b", totals).returns(&["300|45150|1|300"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql(totals).returns(&["300|45150|1|300"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1867. Rows written before a column existed, and NULL sort keys, in an
/// ordered scan of both row formats.
#[test]
fn should_order_rows_of_an_older_table_version_as_well_as_nulls_in_both_row_formats() {
    // Arrange
    let mut database = Database::with(&[]);
    let mut script = Vec::new();
    for (table, storage) in [("heap", ""), ("cols", " WITH (storage = column_store)")] {
        script.extend([
            sql(&format!(
                "CREATE TABLE {table} (id INT PRIMARY KEY, k INT){storage}"
            ))
            .succeeds(),
            sql(&format!("INSERT INTO {table} VALUES (1,2),(2,NULL),(3,1)"))
                .completes("INSERT 0 3"),
            sql(&format!("ALTER TABLE {table} ADD COLUMN later TEXT")).succeeds(),
            sql(&format!(
                "INSERT INTO {table} VALUES (4,NULL,'new'),(5,3,NULL)"
            ))
            .completes("INSERT 0 2"),
            sql(&format!(
                "SELECT id, k, later FROM {table} ORDER BY k DESC NULLS LAST, id DESC"
            ))
            .returns(&[
                "5|3|NULL",
                "1|2|NULL",
                "3|1|NULL",
                "4|NULL|new",
                "2|NULL|NULL",
            ]),
            sql(&format!("SELECT id FROM {table} ORDER BY later, k, id"))
                .returns(&["4", "3", "1", "5", "2"]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
