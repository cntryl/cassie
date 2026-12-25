//! Defects that reviews of other changes found on `main`. The answers are those
//! of `PostgreSQL` 19.

use crate::support_sql_script::{sql, Database};

/// A domain over JSONB distinguishes SQL NULL from a JSON null.
#[test]
fn should_accept_null_twice_in_a_unique_domain_over_jsonb() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN doc AS JSONB",
        "CREATE TABLE t (id INT PRIMARY KEY, d doc)",
        "CREATE UNIQUE INDEX t_d ON t (d)",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (1, NULL), (2, NULL)").completes("INSERT 0 2"),
        sql("INSERT INTO t VALUES (3, 'null')").completes("INSERT 0 1"),
        sql("INSERT INTO t VALUES (4, 'null')").fails("23505"),
        sql("SELECT id, d IS NULL FROM t ORDER BY id").returns(&["1|t", "2|t", "3|f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_name_the_duplicated_key_when_a_unique_index_is_built() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (id INT PRIMARY KEY, e TEXT, n NUMERIC)",
        "INSERT INTO u VALUES (1, 'A', 1.50), (2, 'a', 1.5)",
    ]);
    let script = [
        ("u_e", "lower(e)", "Key (lower(e))=(a) is duplicated."),
        ("u_n", "n", "Key (n)=(1.50) is duplicated."),
        (
            "u_both",
            "n, lower(e)",
            "Key (n, lower(e))=(1.50, a) is duplicated.",
        ),
    ]
    .map(|(name, key, detail)| {
        sql(&format!("CREATE UNIQUE INDEX {name} ON u ({key})"))
            .fails("23505")
            .with_error_field('M', &format!(r#"could not create unique index "{name}""#))
            .with_error_field('D', detail)
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_refuse_a_unique_constraint_over_equal_jsonb_numbers() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE j (id INT PRIMARY KEY, d JSONB)",
        "INSERT INTO j VALUES (1, '2'), (2, '2.0')",
    ]);
    let script = [
        sql("ALTER TABLE j ADD CONSTRAINT j_d UNIQUE (d)").fails("23505"),
        sql("INSERT INTO j VALUES (3, '2')").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

const EVENTS: [&str; 3] = [
    "SET TimeZone = 'UTC'",
    "CREATE TABLE ev (id INT PRIMARY KEY, at TIMESTAMPTZ)",
    "INSERT INTO ev VALUES (1, '2026-03-03 10:00:00+00')",
];

/// A view keeps the instant read in the zone of its definition.
#[test]
fn should_keep_a_time_constant_in_every_clause_of_a_view() {
    // Arrange
    let mut database = Database::with(&EVENTS);
    let queries = [
        "SELECT id FROM ev WHERE at BETWEEN '2026-03-03 10:00' AND '2026-03-03 10:00'",
        "SELECT id FROM ev WHERE at IN ('2026-03-03 10:00', '2026-03-03 11:00')",
        "SELECT ev.id FROM ev JOIN (SELECT 1 AS k) o ON ev.at = '2026-03-03 10:00'",
        "SELECT id FROM (SELECT id FROM ev WHERE at = '2026-03-03 10:00') s",
        "WITH c AS (SELECT id FROM ev WHERE at = '2026-03-03 10:00') SELECT id FROM c",
        "SELECT id FROM ev WHERE at = '2026-03-03 10:00' UNION ALL SELECT id FROM ev WHERE id = 0",
        "SELECT count(*) FROM ev GROUP BY at HAVING at = '2026-03-03 10:00'",
    ];
    let mut script = vec![sql("SET TimeZone = 'UTC'").completes("SET")];
    for (number, query) in queries.iter().enumerate() {
        script.push(sql(&format!("CREATE VIEW v{number} AS {query}")).completes("CREATE VIEW"));
    }
    script.push(sql("SET TimeZone = 'America/New_York'").completes("SET"));
    for number in 0..queries.len() {
        script.push(sql(&format!("SELECT * FROM v{number}")).returns(&["1"]));
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_freeze_only_the_temporal_occurrence_of_a_prepared_insert_literal() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE events (label TEXT, instant TIMESTAMPTZ)"]);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("PREPARE ins AS INSERT INTO events (instant, label) SELECT '2026-03-03 10:00', '2026-03-03 10:00'").completes("PREPARE"),
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("EXECUTE ins").completes("INSERT 0 1"),
        sql("SELECT label, instant FROM events").returns(&["2026-03-03 10:00|2026-03-03 05:00:00-05"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A prepared write keeps the instant read at `PREPARE`.
#[test]
fn should_keep_a_time_constant_of_a_prepared_write() {
    // Arrange
    let mut database = Database::with(&EVENTS);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("PREPARE up AS UPDATE ev SET id = id WHERE at = '2026-03-03 10:00'")
            .completes("PREPARE"),
        sql("PREPARE ins AS INSERT INTO ev SELECT 2, '2026-03-03 10:00'").completes("PREPARE"),
        sql("PREPARE del AS DELETE FROM ev WHERE at = '2026-03-03 10:00'").completes("PREPARE"),
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("EXECUTE up").completes("UPDATE 1"),
        sql("EXECUTE ins").completes("INSERT 0 1"),
        sql("SELECT id, at FROM ev ORDER BY id")
            .returns(&["1|2026-03-03 05:00:00-05", "2|2026-03-03 05:00:00-05"]),
        sql("EXECUTE del").completes("DELETE 2"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_type_every_single_character_catalog_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE k (id INT PRIMARY KEY)"]);
    let char_type = r#""char""#;
    let script = [
        "SELECT pg_typeof(contype) FROM pg_constraint LIMIT 1",
        "SELECT pg_typeof(prokind) FROM pg_proc LIMIT 1",
        "SELECT pg_typeof(typalign) FROM pg_type LIMIT 1",
        "SELECT pg_typeof(typtype) FROM pg_type LIMIT 1",
        "SELECT pg_typeof(c.relkind) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LIMIT 1",
    ]
    .map(|query| sql(query).returns(&[char_type]));

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_distinguish_catalog_character_columns_in_joins_and_report_type_alignment() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ordinary (relkind TEXT)",
        "INSERT INTO ordinary VALUES ('user')",
    ]);
    let script = [
        sql("SELECT pg_typeof(c.relkind), pg_typeof(o.relkind) FROM pg_class c CROSS JOIN ordinary o LIMIT 1")
            .returns(&[r#""char"|text"#]),
        sql("SELECT typname, typalign FROM pg_type WHERE typname IN ('bool', 'int2', 'int4', 'int8', '_int8', 'uuid') ORDER BY typname")
            .returns(&["_int8|d", "bool|c", "int2|s", "int4|i", "int8|d", "uuid|c"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_report_textual_array_and_jsonb_keys_when_a_unique_index_is_built() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (a INT[], j JSONB)",
        r#"INSERT INTO d VALUES ('{1,2}', '{"a":1,"b":2}'), ('{1,2}', '{"b":2,"a":1}')"#,
    ]);
    let script = [
        ("d_a", "a", "Key (a)=({1,2}) is duplicated."),
        ("d_j", "j", r#"Key (j)=({"a": 1, "b": 2}) is duplicated."#),
    ]
    .map(|(name, field, detail)| {
        sql(&format!("CREATE UNIQUE INDEX {name} ON d ({field})"))
            .fails("23505")
            .with_error_field('M', &format!(r#"could not create unique index "{name}""#))
            .with_error_field('D', detail)
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
