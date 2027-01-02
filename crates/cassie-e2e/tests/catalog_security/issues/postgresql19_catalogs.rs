//! PostgreSQL 19 catalog behavior covered by issue #2771.

use crate::support_sql_script::{sql, Database};

/// The rows are those of `PostgreSQL` 19.
///
/// Refs #2771.
#[test]
fn should_describe_column_types_with_standard_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('a')",
        "CREATE DOMAIN dd AS VARCHAR(7)",
        "CREATE TYPE comp AS (a INT)",
        "CREATE TABLE ty (a VARCHAR(10), b VARCHAR, c CHAR(3), e TIME, f TIMESTAMP, \
         g TIMESTAMPTZ, h TIMETZ, i INTERVAL, j NUMERIC(5,2), k REAL, l BYTEA, m UUID, n DATE, \
         o JSON, p JSONB, q INT[], r mood, s dd, t comp, u BIT(3), v VARBIT, w INET, x NAME, \
         y SMALLINT, z TIMESTAMP(3), aa BIGINT, ab mood[], ac VARCHAR(10)[], ad INTERVAL(3), \
         ae TIME(2))",
    ]);
    let script = [sql(
        "SELECT column_name, data_type, character_maximum_length, numeric_precision, \
         numeric_scale, datetime_precision, udt_name, domain_name \
         FROM information_schema.columns WHERE table_name = 'ty' ORDER BY ordinal_position",
    )
    .returns(&[
        "a|character varying|10|NULL|NULL|NULL|varchar|NULL",
        "b|character varying|NULL|NULL|NULL|NULL|varchar|NULL",
        "c|character|3|NULL|NULL|NULL|bpchar|NULL",
        "e|time without time zone|NULL|NULL|NULL|6|time|NULL",
        "f|timestamp without time zone|NULL|NULL|NULL|6|timestamp|NULL",
        "g|timestamp with time zone|NULL|NULL|NULL|6|timestamptz|NULL",
        "h|time with time zone|NULL|NULL|NULL|6|timetz|NULL",
        "i|interval|NULL|NULL|NULL|6|interval|NULL",
        "j|numeric|NULL|5|2|NULL|numeric|NULL",
        "k|real|NULL|24|NULL|NULL|float4|NULL",
        "l|bytea|NULL|NULL|NULL|NULL|bytea|NULL",
        "m|uuid|NULL|NULL|NULL|NULL|uuid|NULL",
        "n|date|NULL|NULL|NULL|0|date|NULL",
        "o|json|NULL|NULL|NULL|NULL|json|NULL",
        "p|jsonb|NULL|NULL|NULL|NULL|jsonb|NULL",
        "q|ARRAY|NULL|NULL|NULL|NULL|_int4|NULL",
        "r|USER-DEFINED|NULL|NULL|NULL|NULL|mood|NULL",
        "s|character varying|7|NULL|NULL|NULL|varchar|dd",
        "t|USER-DEFINED|NULL|NULL|NULL|NULL|comp|NULL",
        "u|bit|3|NULL|NULL|NULL|bit|NULL",
        "v|bit varying|NULL|NULL|NULL|NULL|varbit|NULL",
        "w|inet|NULL|NULL|NULL|NULL|inet|NULL",
        "x|name|NULL|NULL|NULL|NULL|name|NULL",
        "y|smallint|NULL|16|0|NULL|int2|NULL",
        "z|timestamp without time zone|NULL|NULL|NULL|3|timestamp|NULL",
        "aa|bigint|NULL|64|0|NULL|int8|NULL",
        "ab|ARRAY|NULL|NULL|NULL|NULL|_mood|NULL",
        "ac|ARRAY|NULL|NULL|NULL|NULL|_varchar|NULL",
        "ad|interval|NULL|NULL|NULL|3|interval|NULL",
        "ae|time without time zone|NULL|NULL|NULL|2|time|NULL",
    ])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The rows are those of `PostgreSQL` 19.
///
/// Refs #2771.
#[test]
fn should_show_sequence_defaults_as_the_search_path_finds_them() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE public.ser (id SERIAL)",
        "CREATE TABLE s1.ser (id SERIAL)",
        "CREATE SEQUENCE q START 100",
        "CREATE SEQUENCE s1.q START 500",
        "CREATE TABLE s1.fed (a INT DEFAULT nextval('public.q'))",
        "ALTER TABLE s1.fed ALTER COLUMN a SET DEFAULT nextval('q'::regclass)",
    ]);
    let columns = "SELECT table_schema, column_default FROM information_schema.columns \
                   WHERE table_name = 'ser' ORDER BY 1";
    let attributes = "SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d \
                      JOIN pg_class c ON c.oid = d.adrelid WHERE c.relname = 'ser' ORDER BY 1";
    let hidden = [
        sql("CREATE TEMP TABLE ser (id SERIAL)").succeeds(),
        // The temporary sequence hides the one of `public`.
        sql("SELECT column_default FROM information_schema.columns \
             WHERE table_name = 'ser' AND table_schema <> 's1' ORDER BY 1")
        .returns(&[
            "nextval('public.ser_id_seq'::regclass)",
            "nextval('ser_id_seq'::regclass)",
        ]),
    ];
    let script = [
        sql(columns).returns(&[
            "public|nextval('ser_id_seq'::regclass)",
            "s1|nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql("INSERT INTO s1.fed DEFAULT VALUES RETURNING a").returns(&["100"]),
        // A serial or identity column uses its own sequence, whatever `public` holds.
        sql("CREATE SEQUENCE own_id_seq START 900").succeeds(),
        sql("CREATE SEQUENCE own_n_seq START 900").succeeds(),
        sql("CREATE TABLE s1.own (id SERIAL, n INT GENERATED ALWAYS AS IDENTITY)").succeeds(),
        sql("ALTER TABLE s1.own ADD COLUMN m SERIAL").succeeds(),
        sql("INSERT INTO s1.own DEFAULT VALUES RETURNING id, n, m").returns(&["1|1|1"]),
        sql("SET search_path TO s1").succeeds(),
        sql(columns).returns(&[
            "public|nextval('public.ser_id_seq'::regclass)",
            "s1|nextval('ser_id_seq'::regclass)",
        ]),
        sql("SET search_path TO pg_catalog").succeeds(),
        sql(columns).returns(&[
            "public|nextval('public.ser_id_seq'::regclass)",
            "s1|nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql(attributes).returns(&[
            "nextval('public.ser_id_seq'::regclass)",
            "nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql("RESET search_path").succeeds(),
    ];

    // Act
    let differences = database.differences(&script) + &database.differences(&hidden);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2771.
#[test]
fn should_index_a_quoted_function_call_like_a_plain_one() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE words (a INT, b TEXT, \"lower\" TEXT, \"odd(name\" INT, \"f(a)\" INT)",
    ]);
    let script = [
        sql("CREATE INDEX words_cut ON words (\"substring\"(b, 1, 2))").succeeds(),
        sql("CREATE UNIQUE INDEX words_low ON words (\"lower\"(b) DESC)").succeeds(),
        sql("CREATE INDEX words_name ON words (\"lower\")").succeeds(),
        sql("CREATE INDEX words_odd ON words (\"odd(name\", \"f(a)\")").succeeds(),
        sql("INSERT INTO words VALUES (1, 'Abc', 'x')").succeeds(),
        sql("SELECT a FROM words WHERE substring(b, 1, 2) = 'Ab'").returns(&["1"]),
        sql("INSERT INTO words VALUES (2, 'aBC', 'x')").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
