//! Open issues about vectors: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2489.
#[test]
fn should_treat_a_missing_vector_the_same_way_on_every_read() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (k INT PRIMARY KEY, g INT, v VECTOR(2))",
        "INSERT INTO d VALUES (1, 7, '[1,0]'), (2, 7, NULL), (3, 8, '[0,1]')",
        "CREATE INDEX d_g ON d (g)",
    ]);
    let script = [
        sql("SELECT k, vector_distance(v, '[1,0]') IS NULL FROM d ORDER BY k")
            .returns(&["1|f", "2|t", "3|f"]),
        sql("SELECT k, vector_score(v, '[1,0]') IS NULL FROM d ORDER BY k")
            .returns(&["1|f", "2|t", "3|f"]),
        sql("SELECT vector_distance('[1,0]', NULL), vector_score('[1,0]', NULL)")
            .returns(&["NULL|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s LIMIT 5")
            .returns(&["1|0", "2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s DESC LIMIT 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s NULLS FIRST LIMIT 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d WHERE g = 7 ORDER BY s LIMIT 1 OFFSET 1")
            .returns(&["2|NULL"]),
        sql("SELECT k, g, v <-> '[1,0]' AS s FROM d ORDER BY s DESC LIMIT 1")
            .returns(&["2|7|NULL"]),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 5").returns(&[
            "1|0",
            "3|1.4142135623730951",
            "2|NULL",
        ]),
        sql("CREATE INDEX d_v ON d USING hnsw (v vector_l2_ops)").completes("CREATE INDEX"),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 1 OFFSET 2").returns(&["2|NULL"]),
        sql("DROP INDEX d_v").completes("DROP INDEX"),
        sql("CREATE INDEX d_v ON d USING ivfflat (v vector_l2_ops) WITH (lists = 1)")
            .completes("CREATE INDEX"),
        sql("SELECT k, v <-> '[1,0]' AS s FROM d ORDER BY s LIMIT 1 OFFSET 2").returns(&["2|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2464. An eligible `ORDER BY ... LIMIT` uses the index for each select list.
#[test]
fn should_use_a_vector_index_when_the_distance_is_not_selected() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    crate::support_sql::install_vector_extension(&cassie);
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    };
    run("CREATE TABLE d (id INT PRIMARY KEY, body TEXT, e VECTOR(2))");
    run("INSERT INTO d VALUES (1, 'a', '[1,0]'), (2, 'b', '[2,0]'), (3, 'c', '[5,0]')");
    run("CREATE INDEX d_e ON d USING hnsw (e vector_l2_ops)");
    let searches = || {
        cassie.metrics()["vector"]["hnsw_executions"]
            .as_u64()
            .expect("counter of searches")
    };
    let order = "FROM d ORDER BY e <-> '[0,0]' LIMIT 2";
    let before = searches();
    let selected = run(&format!("SELECT id, e <-> '[0,0]' AS distance {order}"));
    assert_eq!(searches() - before, 1, "the two-column form uses the index");
    let ids = selected
        .iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>();

    for select_list in ["id", "id, body", "*"] {
        let statement = format!("SELECT {select_list} {order}");
        let before = searches();

        // Act
        let rows = run(&statement);
        let plan = run(&format!("EXPLAIN {statement}"));

        // Assert
        assert_eq!(searches() - before, 1, "{statement}");
        let found = rows.iter().map(|row| row[0].clone()).collect::<Vec<_>>();
        assert_eq!(found, ids, "{statement}");
        assert!(
            plan[0][0]
                .as_str()
                .is_some_and(|plan| plan.contains("vector_ann")),
            "{statement}: {plan:?}"
        );
    }
}

/// Refs #2464. Rows without a vector, a filter, an offset as well as open changes
/// give the rows of the same table without an index.
#[test]
fn should_give_the_rows_of_an_exact_scan_when_the_distance_is_not_selected() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    crate::support_sql::install_vector_extension(&cassie);
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    };
    for table in ["d", "x"] {
        run(&format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, k INT, e VECTOR(2))"
        ));
        run(&format!(
            "INSERT INTO {table} SELECT g, g % 3, ('[' || g || ',0]')::vector \
             FROM generate_series(1, 40) g"
        ));
        run(&format!("INSERT INTO {table} VALUES (90, 1, NULL)"));
    }
    run("CREATE INDEX d_e ON d USING hnsw (e vector_l2_ops)");
    run("CREATE INDEX d_k ON d (k)");
    let queries = [
        "SELECT id FROM t ORDER BY e <-> '[0,0]' LIMIT 3 OFFSET 38",
        "SELECT id FROM t WHERE k = 1 ORDER BY e <-> '[5.2,0]' LIMIT 3",
        "SELECT id, k FROM t WHERE k = 1 ORDER BY e <-> '[5.2,0]' LIMIT 30",
        "SELECT * FROM t ORDER BY e <-> '[0,0]' DESC LIMIT 2",
        "SELECT id FROM t ORDER BY e <-> '[0,0]' NULLS FIRST LIMIT 2",
    ];
    let differences = || {
        queries
            .iter()
            .filter(|query| {
                let on = |table: &str| run(&query.replace("FROM t", &format!("FROM {table}")));
                on("d") != on("x")
            })
            .collect::<Vec<_>>()
    };

    // Act
    let committed = differences();
    run("BEGIN");
    for table in ["d", "x"] {
        run(&format!("INSERT INTO {table} VALUES (0, 1, '[5,0]')"));
    }
    let open = differences();
    run("ROLLBACK");

    // Assert
    assert_eq!(committed, Vec::<&&str>::new());
    assert_eq!(open, Vec::<&&str>::new());
}

/// Refs #2465. The names, ranges and defaults are those of `pgvector`.
#[test]
fn should_manage_the_pgvector_search_options_of_a_session() {
    // Arrange
    let mut database = Database::with(&[]);
    let mut script = Vec::new();
    for (name, default, highest) in [
        ("hnsw.ef_search", "40", 1_000),
        ("ivfflat.probes", "1", 32_768),
    ] {
        let show = format!("SHOW {name}");
        script.extend([
            sql(&show).returns(&[default]),
            sql(&format!("SET {name} = 100")).completes("SET"),
            sql(&show).returns(&["100"]),
            sql("BEGIN").completes("BEGIN"),
            sql(&format!("SET LOCAL {name} = {highest}")).completes("SET"),
            sql(&show).returns(&[&highest.to_string()]),
            sql("COMMIT").completes("COMMIT"),
            sql(&show).returns(&["100"]),
            sql(&format!("SET {name} = 0")).fails("22023"),
            sql(&format!("SET {name} = {}", highest + 1)).fails("22023"),
            sql(&format!("RESET {name}")).completes("RESET"),
            sql(&show).returns(&[default]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2465. A query searches with the value of its session.
#[test]
fn should_probe_as_many_lists_as_the_session_asks_for() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "ivfflat-probes",
        &[
            "CREATE EXTENSION IF NOT EXISTS vector",
            "CREATE TABLE d (id INT PRIMARY KEY, e VECTOR(2))",
            "INSERT INTO d VALUES (1, '[1,0]'), (2, '[2,0]'), (3, '[3,0]'), (4, '[50,50]'), \
             (5, '[51,50]'), (6, '[52,50]'), (7, '[0,90]'), (8, '[1,90]'), (9, '[2,90]')",
            "CREATE INDEX d_e ON d USING ivfflat (e vector_l2_ops) WITH (lists = 3)",
        ],
    );
    let probed = |probes: u64| {
        fixture.execute(&format!("SET ivfflat.probes = {probes}"))?;
        let total = || {
            fixture.cassie.metrics()["vector"]["ivfflat_probes_total"]
                .as_u64()
                .unwrap_or_default()
        };
        let before = total();
        fixture.execute(
            "SELECT id, e <-> '[0,0]' AS distance FROM d ORDER BY e <-> '[0,0]' LIMIT 1",
        )?;
        Ok::<u64, cassie_runtime::CassieError>(total() - before)
    };

    // Act
    let outcomes = [2, 3].map(|probes| probed(probes).map_err(|error| error.to_string()));

    // Assert
    assert_eq!(outcomes, [Ok(2), Ok(3)]);
}
