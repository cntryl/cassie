//! The column default across `ALTER COLUMN ... TYPE`.

use cassie::app::{Cassie, CassieSession};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::{DataType, Value};

use crate::support_catalog_directory::CatalogDirectory;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn fixture(label: &str, setup: &[&str]) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    fixture
        .cassie
        .startup()
        .expect("bootstrap canonical catalog");
    for sql in setup {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    fixture
}

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn refusal(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// The value a column of the last inserted row got from its default.
fn inserted(fixture: &SqlFixture, table: &str) -> Value {
    run(fixture, &format!("INSERT INTO {table} (k) VALUES (9)"));
    fixture.rows(&format!("SELECT a::text FROM {table} WHERE k = 9"))[0][0].clone()
}

#[test]
fn should_refuse_a_type_change_when_the_default_has_no_assignment_cast() {
    // Arrange
    let cases = [
        ("TEXT DEFAULT '{}'", "'{}'", "JSONB USING a::jsonb"),
        ("TEXT DEFAULT '5'", "'6'", "INT USING a::int"),
        ("INT DEFAULT 1", "2", "BOOLEAN USING true"),
        (
            "TEXT DEFAULT '2020-01-02'",
            "'2021-01-02'",
            "DATE USING a::date",
        ),
        (
            "TIMESTAMP DEFAULT now()",
            "'2020-01-02 03:04:05'",
            "INT USING 1",
        ),
    ];

    for (declared, stored, altered) in cases {
        let fixture = fixture(
            "type-default-refused",
            &[
                &format!("CREATE TABLE refused (k INT, a {declared})"),
                "CREATE INDEX refused_a ON refused (a)",
                &format!("INSERT INTO refused VALUES (1, {stored})"),
            ],
        );
        let before = fixture.rows("SELECT k, a::text, pg_typeof(a)::text FROM refused");

        // Act
        let state = refusal(
            &fixture,
            &format!("ALTER TABLE refused ALTER COLUMN a TYPE {altered}"),
        );

        // Assert
        assert_eq!(state, "42804", "{declared} -> {altered}");
        assert_eq!(
            fixture.rows("SELECT k, a::text, pg_typeof(a)::text FROM refused"),
            before,
            "{declared} -> {altered}"
        );
        assert_eq!(
            fixture.rows(&format!("SELECT k FROM refused WHERE a = {stored}")),
            vec![vec![Value::Int64(1)]],
            "{declared} -> {altered}"
        );
        assert_ne!(inserted(&fixture, "refused"), Value::Null, "{declared}");
    }
}

#[test]
fn should_refuse_a_row_whose_default_does_not_fit_the_new_type() {
    // Arrange
    let cases = [
        ("INT DEFAULT 100000", "SMALLINT USING 1", "22003"),
        (
            "TEXT DEFAULT 'abcdef'",
            "VARCHAR(3) USING left(a, 3)",
            "22001",
        ),
    ];

    for (declared, altered, expected) in cases {
        let fixture = fixture(
            "type-default-range",
            &[&format!("CREATE TABLE unfit (k INT, a {declared})")],
        );

        fixture
            .execute(&format!("ALTER TABLE unfit ALTER COLUMN a TYPE {altered}"))
            .expect("change the type");

        // Act
        let state = refusal(&fixture, "INSERT INTO unfit (k) VALUES (1)");

        // Assert
        assert_eq!(state, expected, "{declared} -> {altered}");
    }
}

#[test]
fn should_convert_a_literal_default_to_the_new_type() {
    // Arrange
    let cases = [
        ("INT DEFAULT 0", "TEXT USING a::text", "0"),
        ("INT DEFAULT 3", "NUMERIC(6,2) USING a", "3.00"),
        ("FLOAT DEFAULT 2.7", "INT USING a", "3"),
        ("BOOLEAN DEFAULT 'f'", "TEXT USING a::text", "false"),
        (
            r#"JSONB DEFAULT '{"b":1}'"#,
            "TEXT USING a::text",
            r#"{"b": 1}"#,
        ),
        (
            "TIMESTAMP DEFAULT '2020-01-02 03:04:05'",
            "DATE USING a",
            "2020-01-02",
        ),
        ("INT[] DEFAULT '{1,2}'", "BIGINT[] USING a", "{1,2}"),
        ("TEXT DEFAULT 'ab'", "VARCHAR(3) USING a", "ab"),
    ];

    for (declared, altered, expected) in cases {
        let fixture = fixture(
            "type-default-converted",
            &[&format!("CREATE TABLE converted (k INT, a {declared})")],
        );

        // Act
        run(
            &fixture,
            &format!("ALTER TABLE converted ALTER COLUMN a TYPE {altered}"),
        );

        // Assert
        assert_eq!(
            inserted(&fixture, "converted"),
            text(expected),
            "{declared} -> {altered}"
        );
    }
}

#[test]
fn should_keep_an_enum_default_as_its_label_in_a_text_column() {
    // Arrange
    let fixture = fixture(
        "type-default-enum",
        &[
            "CREATE TYPE type_default_mood AS ENUM ('sad', 'ok')",
            "CREATE TABLE moods (k INT, a type_default_mood DEFAULT 'ok')",
        ],
    );

    // Act
    run(
        &fixture,
        "ALTER TABLE moods ALTER COLUMN a TYPE TEXT USING a",
    );

    // Assert
    assert_eq!(inserted(&fixture, "moods"), text("ok"));
}

#[test]
fn should_drop_the_domain_default_with_the_domain_type() {
    // Arrange
    let fixture = fixture(
        "type-default-domain",
        &[
            "CREATE DOMAIN type_default_seven AS INT DEFAULT 7",
            "CREATE TABLE sevens (k INT, a type_default_seven)",
        ],
    );

    // Act
    run(
        &fixture,
        "ALTER TABLE sevens ALTER COLUMN a TYPE TEXT USING a",
    );

    // Assert
    assert_eq!(inserted(&fixture, "sevens"), Value::Null);
}

#[test]
fn should_keep_a_volatile_default_the_new_type_can_hold() {
    // Arrange
    let cases = [
        ("TIMESTAMP DEFAULT now()", "DATE USING a", "date"),
        ("TIMESTAMP DEFAULT now()", "TEXT USING a::text", "text"),
        (
            "DATE DEFAULT CURRENT_DATE",
            "TIMESTAMP USING a",
            "timestamp without time zone",
        ),
        (
            "UUID DEFAULT gen_random_uuid()",
            "TEXT USING a::text",
            "text",
        ),
        ("DATE DEFAULT CURRENT_DATE", "NAME USING a::text", "name"),
        (
            "TIMESTAMP DEFAULT now()",
            "CHAR(40) USING a::char(40)",
            "character",
        ),
    ];

    for (declared, altered, type_name) in cases {
        let fixture = fixture(
            "type-default-volatile",
            &[&format!(
                "CREATE TABLE volatile_default (k INT, a {declared})"
            )],
        );

        // Act
        run(
            &fixture,
            &format!("ALTER TABLE volatile_default ALTER COLUMN a TYPE {altered}"),
        );
        run(&fixture, "INSERT INTO volatile_default (k) VALUES (1)");

        // Assert
        assert_eq!(
            fixture.rows("SELECT a IS NULL, pg_typeof(a)::text FROM volatile_default"),
            vec![vec![Value::Bool(false), text(type_name)]],
            "{declared} -> {altered}"
        );
    }
}

#[test]
fn should_keep_sequence_columns_working_after_a_wider_type() {
    // Arrange
    let fixture = fixture(
        "type-default-identity",
        &[
            "CREATE TABLE widened (k INT, a SERIAL, \
             b INT GENERATED ALWAYS AS IDENTITY, \
             c INT GENERATED BY DEFAULT AS IDENTITY (MAXVALUE 100))",
            "INSERT INTO widened (k) VALUES (1)",
        ],
    );

    // Act
    run(
        &fixture,
        "ALTER TABLE widened ALTER COLUMN a TYPE BIGINT USING a, \
         ALTER COLUMN b TYPE BIGINT USING b, ALTER COLUMN c TYPE BIGINT USING c",
    );
    run(&fixture, "INSERT INTO widened (k) VALUES (2)");

    // Assert
    assert_eq!(
        fixture.rows("SELECT a, b, c FROM widened ORDER BY k"),
        vec![vec![Value::Int64(1); 3], vec![Value::Int64(2); 3]]
    );
    let sequence = |name: &str| {
        let metadata = fixture.cassie.catalog.get_sequence(name);
        metadata.map(|metadata| (metadata.data_type, metadata.max_value))
    };
    assert_eq!(
        sequence("widened_b_seq"),
        Some((DataType::BigInt, i64::MAX))
    );
    assert_eq!(sequence("widened_c_seq"), Some((DataType::BigInt, 100)));
}

#[test]
fn should_keep_a_serial_default_working_in_a_text_column() {
    // Arrange
    let fixture = fixture(
        "type-default-serial-text",
        &[
            "CREATE TABLE numbered (k INT, a SERIAL)",
            "INSERT INTO numbered (k) VALUES (1)",
        ],
    );

    // Act
    run(
        &fixture,
        "ALTER TABLE numbered ALTER COLUMN a TYPE TEXT USING a::text",
    );

    // Assert
    assert_eq!(inserted(&fixture, "numbered"), text("2"));
}

#[test]
fn should_refuse_an_identity_column_a_type_without_integers() {
    // Arrange
    let fixture = fixture(
        "type-default-identity-text",
        &["CREATE TABLE identified (k INT, a INT GENERATED ALWAYS AS IDENTITY)"],
    );

    // Act
    let state = refusal(
        &fixture,
        "ALTER TABLE identified ALTER COLUMN a TYPE TEXT USING a",
    );

    // Assert
    assert_eq!(state, "22023");
    assert_eq!(inserted(&fixture, "identified"), text("1"));
}

#[test]
fn should_change_the_type_when_the_default_is_dropped_or_null() {
    // Arrange
    let fixture = fixture(
        "type-default-dropped",
        &["CREATE TABLE cleared (k INT, a TEXT DEFAULT '{}', b TEXT DEFAULT NULL)"],
    );

    // Act
    run(
        &fixture,
        "ALTER TABLE cleared ALTER COLUMN a DROP DEFAULT, \
         ALTER COLUMN a TYPE JSONB USING a::jsonb, ALTER COLUMN b TYPE INT USING b::int",
    );

    // Assert
    assert_eq!(inserted(&fixture, "cleared"), Value::Null);
    assert_eq!(
        fixture.rows("SELECT b FROM cleared"),
        vec![vec![Value::Null]]
    );
}

#[test]
fn should_apply_a_converted_default_wherever_defaults_apply() {
    // Arrange
    let fixture = fixture(
        "type-default-adapters",
        &["CREATE TABLE adapters (k INT, a INT DEFAULT 4)"],
    );
    let copy = CopyStatement {
        table: "adapters".to_string(),
        columns: vec!["k".to_string()],
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    run(
        &fixture,
        "ALTER TABLE adapters ALTER COLUMN a TYPE TEXT USING a::text, \
         ADD COLUMN z INT DEFAULT 8",
    );
    run(&fixture, "INSERT INTO adapters (k, a) VALUES (1, DEFAULT)");
    fixture
        .cassie
        .copy_from_csv_stdin(&fixture.session, &copy, b"2\n")
        .expect("copy a row without the column");

    // Assert
    assert_eq!(
        fixture.rows("SELECT k, a, z FROM adapters ORDER BY k"),
        vec![
            vec![Value::Int64(1), text("4"), Value::Int64(8)],
            vec![Value::Int64(2), text("4"), Value::Int64(8)],
        ]
    );
}

fn open(directory: &CatalogDirectory) -> (Cassie, CassieSession) {
    let cassie = Cassie::new_with_data_dir_and_config(
        &directory.0,
        cassie::config::CassieRuntimeConfig::default(),
    )
    .expect("open local-storage Cassie");
    cassie.startup().expect("start local-storage Cassie");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("execute {sql}: {error}"))
        .rows()
        .to_vec()
}

#[test]
fn should_keep_converted_defaults_after_a_restart() {
    // Arrange
    let directory = CatalogDirectory::new("type-default-restart");
    {
        let (cassie, session) = open(&directory);
        for sql in [
            "CREATE TABLE reopened (k INT, a INT DEFAULT 6, \
             b INT GENERATED BY DEFAULT AS IDENTITY)",
            "ALTER TABLE reopened ALTER COLUMN a TYPE TEXT USING a::text, \
             ALTER COLUMN b TYPE BIGINT USING b",
        ] {
            execute(&cassie, &session, sql);
        }
    }

    // Act
    let (cassie, session) = open(&directory);
    execute(&cassie, &session, "INSERT INTO reopened (k) VALUES (1)");
    let rows = execute(&cassie, &session, "SELECT a, b FROM reopened");

    // Assert
    assert_eq!(rows, vec![vec![text("6"), Value::Int64(1)]]);
    assert_eq!(
        cassie
            .catalog
            .get_sequence("reopened_b_seq")
            .map(|metadata| metadata.data_type),
        Some(DataType::BigInt)
    );
}
