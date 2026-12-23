//! Sequence default privileges follow columns by their exact names.
use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

fn writer_on(table_definition: &str) -> (Cassie, CassieSession) {
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory Cassie");
    cassie.startup().expect("startup");
    let root = cassie
        .authenticate_role("root", Some(crate::support_sql::test_root_password()), None)
        .expect("root login");
    for sql in [
        table_definition,
        "CREATE ROLE quoted_writer LOGIN PASSWORD 'quoted-writer-secret'",
        "GRANT USAGE ON SCHEMA public TO quoted_writer",
        "GRANT SELECT, INSERT, UPDATE ON TABLE public.quoted_defaults TO quoted_writer",
    ] {
        cassie
            .execute_sql(&root, sql, Vec::new())
            .unwrap_or_else(|error| panic!("setup: {sql}: {error}"));
    }
    let writer = cassie
        .authenticate_role(
            "quoted_writer",
            Some("quoted-writer-secret"),
            Some("postgres".to_owned()),
        )
        .expect("authenticate writer");
    (cassie, writer)
}

#[test]
fn should_require_sequence_privilege_for_an_omitted_column_beside_its_case_twin() {
    // Arrange
    let (cassie, writer) =
        writer_on("CREATE TABLE public.quoted_defaults (k INTEGER, \"K\" SERIAL, body TEXT)");

    // Act
    let inserted = cassie.execute_sql(
        &writer,
        "INSERT INTO public.quoted_defaults (k, body) VALUES (1, 'x')",
        Vec::new(),
    );

    // Assert
    assert!(matches!(inserted, Err(CassieError::InsufficientPrivilege)));
}

#[test]
fn should_require_sequence_privilege_to_reset_a_quoted_column_to_default() {
    // Arrange
    let (cassie, writer) =
        writer_on("CREATE TABLE public.quoted_defaults (\"Seq\" SERIAL, body TEXT)");

    // Act
    let supplied = cassie.execute_sql(
        &writer,
        "INSERT INTO public.quoted_defaults (\"Seq\", body) VALUES (7, 'x')",
        Vec::new(),
    );
    let reset = cassie.execute_sql(
        &writer,
        "UPDATE public.quoted_defaults SET \"Seq\" = DEFAULT",
        Vec::new(),
    );

    // Assert
    assert!(supplied.is_ok(), "{supplied:?}");
    assert!(matches!(reset, Err(CassieError::InsufficientPrivilege)));
}
