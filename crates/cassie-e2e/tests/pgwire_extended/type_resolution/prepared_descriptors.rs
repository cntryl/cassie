//! Prepared result descriptors after catalog changes and rollback.

use crate::support_parameter_occurrence_wire::{Step, run_script};
use crate::support_pgwire as wire;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

fn error_response_fields(frames: &[(u8, Vec<u8>)]) -> Vec<(char, String)> {
    frames
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .map_or_default(|(_, payload)| wire::parse_error_fields(payload))
}

const SIZING_BUDGET: usize = 64 * 1024;

type DescriptorFrames = Vec<(u8, Vec<u8>)>;
type DescriptorIo = (
    tokio::net::tcp::OwnedReadHalf,
    tokio::net::tcp::OwnedWriteHalf,
);

#[test]
fn should_bound_retained_prepared_descriptors_by_connection_query_budget() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        cassie::config::CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = SIZING_BUDGET;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(SIZING_BUDGET);

    // Act
    let evidence = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(probe_descriptor_memory(config));

    // Assert
    assert_eq!(
        evidence.parsed,
        vec![(b'1', vec![]), (b'1', vec![]), (b'Z', vec![b'I'])]
    );
    assert_eq!(wire::error_code(&evidence.described), None);
    assert!(evidence.described.iter().any(|(tag, _)| *tag == b'T'));
    assert_eq!(evidence.existing_under_pressure, evidence.described);
    assert_eq!(wire::error_code(&evidence.denied).as_deref(), Some("54000"));
    let denied_bytes = format!(
        "{} > {}",
        evidence.connection_budget + 1,
        evidence.connection_budget
    );
    assert!(
        error_response_fields(&evidence.denied)
            .iter()
            .any(|(field, message)| *field == 'M' && message.ends_with(&denied_bytes))
    );
    assert!(
        !evidence
            .denied
            .iter()
            .any(|(tag, _)| matches!(*tag, b't' | b'T'))
    );
    assert_eq!(evidence.re_described, evidence.described);
    assert_eq!(evidence.recorded_retry_bytes, evidence.descriptor_bytes);
    assert_eq!(wire::error_code(&evidence.recovery), None);
    assert_eq!(
        wire::data_rows(&evidence.recovery),
        vec![vec![Some("42".to_owned())]]
    );
}

async fn probe_descriptor_memory(
    mut config: cassie::config::CassieRuntimeConfig,
) -> DescriptorEvidence {
    let sizing = describe_first(config.clone()).await;
    let connection_budget = sizing.retained_total + sizing.descriptor_bytes - 1;
    drop(sizing.wire_io);
    sizing.server.stop().await;

    // The connection owns its retained descriptors under this exact limit.
    // Prepare and Describe workers each get independent transient headroom.
    config.limits.query_memory_budget_bytes =
        usize::try_from(connection_budget).expect("small fixture");
    let PreparedPair {
        runtime,
        server,
        mut wire_io,
        parsed,
        described,
        retained_total,
        descriptor_bytes,
    } = describe_first(config).await;
    assert_eq!(retained_total + descriptor_bytes - 1, connection_budget);

    let existing_under_pressure =
        descriptor_cycle(&mut wire_io, vec![wire::describe_statement_frame("first")]).await;
    let denied =
        descriptor_cycle(&mut wire_io, vec![wire::describe_statement_frame("second")]).await;
    let closed = descriptor_cycle(&mut wire_io, vec![wire::close_statement_frame("first")]).await;
    assert_eq!(closed, vec![(b'3', vec![]), (b'Z', vec![b'I'])]);
    let remaining_bytes = runtime
        .snapshot()
        .query
        .shared_current_accounted_memory_bytes;
    let re_described =
        descriptor_cycle(&mut wire_io, vec![wire::describe_statement_frame("second")]).await;
    let retried_snapshot = runtime.snapshot();
    let closed = descriptor_cycle(&mut wire_io, vec![wire::close_statement_frame("second")]).await;
    assert_eq!(closed, vec![(b'3', vec![]), (b'Z', vec![b'I'])]);
    wire::write_frames(
        &mut wire_io.1,
        vec![wire::simple_query_frame("SELECT 42 AS recovery")],
    )
    .await;
    let recovery =
        wire::read_frames_until_ready_within(&mut wire_io.0, Duration::from_secs(5)).await;
    drop(wire_io);
    server.stop().await;
    DescriptorEvidence {
        connection_budget,
        parsed,
        described,
        existing_under_pressure,
        denied,
        re_described,
        recovery,
        descriptor_bytes,
        recorded_retry_bytes: retried_snapshot.query.shared_current_accounted_memory_bytes
            - remaining_bytes,
    }
}

struct PreparedPair {
    runtime: Arc<cassie::runtime::RuntimeState>,
    server: wire::PgwireServer,
    wire_io: DescriptorIo,
    parsed: DescriptorFrames,
    described: DescriptorFrames,
    retained_total: u64,
    descriptor_bytes: u64,
}

async fn describe_first(config: cassie::config::CassieRuntimeConfig) -> PreparedPair {
    let cassie = cassie::app::Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let runtime = Arc::clone(cassie.runtime());
    let server = wire::spawn_server(cassie).await;
    let socket = tokio::net::TcpStream::connect(server.addr)
        .await
        .expect("connect");
    let mut wire_io = socket.into_split();
    wire::complete_startup(&mut wire_io.0, &mut wire_io.1).await;
    // EXPLAIN has fixed result metadata and Describe does not compile its plan.
    let sql = "EXPLAIN SELECT 1";
    let parsed = descriptor_cycle(
        &mut wire_io,
        vec![
            wire::parse_frame("first", sql),
            wire::parse_frame("second", sql),
        ],
    )
    .await;
    assert_eq!(
        wire::error_code(&parsed),
        None,
        "both prepared statements must fit: {parsed:?}"
    );
    let parsed_bytes = runtime
        .snapshot()
        .query
        .shared_current_accounted_memory_bytes;
    let described =
        descriptor_cycle(&mut wire_io, vec![wire::describe_statement_frame("first")]).await;
    assert_eq!(
        wire::error_code(&described),
        None,
        "first descriptor must fit: {described:?}"
    );
    let retained_total = runtime
        .snapshot()
        .query
        .shared_current_accounted_memory_bytes;
    let descriptor_bytes = retained_total - parsed_bytes;
    assert!(
        descriptor_bytes > 1,
        "successful Describe retains its descriptor"
    );
    PreparedPair {
        runtime,
        server,
        wire_io,
        parsed,
        described,
        retained_total,
        descriptor_bytes,
    }
}

struct DescriptorEvidence {
    connection_budget: u64,
    parsed: DescriptorFrames,
    described: DescriptorFrames,
    existing_under_pressure: DescriptorFrames,
    denied: DescriptorFrames,
    re_described: DescriptorFrames,
    recovery: DescriptorFrames,
    descriptor_bytes: u64,
    recorded_retry_bytes: u64,
}

async fn descriptor_cycle(
    (reader, writer): &mut DescriptorIo,
    mut frames: Vec<Vec<u8>>,
) -> DescriptorFrames {
    frames.push(wire::sync_frame());
    wire::write_frames(writer, frames).await;
    wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await
}

#[test]
fn should_reject_changed_result_types_given_a_prepared_statement_when_ddl_changes_its_output_type()
{
    // Arrange
    let statement = "issue_904_changed_result_type";
    let first_portal = "issue_904_changed_result_type_first";
    let changed_portal = "issue_904_changed_result_type_changed";
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(
            "CREATE TABLE issue_904_prepared_result (id INT PRIMARY KEY, value INT)",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "INSERT INTO issue_904_prepared_result VALUES (1, 7)",
        )]),
        Step::ParseFlush(wire::parse_frame_with_types(
            statement,
            "SELECT value FROM issue_904_prepared_result WHERE id = $1",
            &[23],
        )),
        Step::ThroughReady(vec![
            wire::describe_statement_frame(statement),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame(first_portal, statement, &["1"]),
            wire::describe_portal_frame(first_portal),
            wire::execute_frame(first_portal),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "DROP TABLE issue_904_prepared_result",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "CREATE TABLE issue_904_prepared_result (id INT PRIMARY KEY, value TEXT)",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "INSERT INTO issue_904_prepared_result VALUES (1, 'seven')",
        )]),
        Step::ThroughReady(vec![
            wire::bind_frame(changed_portal, statement, &["1"]),
            wire::execute_frame(changed_portal),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame("SELECT 42 AS recovery")]),
    ];

    // Act
    let batches = run_script("issue-904-prepared-result-type-change", steps);

    // Assert
    assert_replaced_result_type_is_rejected(&batches);
}

fn assert_replaced_result_type_is_rejected(batches: &[Vec<(u8, Vec<u8>)>]) {
    assert_eq!(
        wire::error_code(&batches[0]),
        None,
        "table setup: {:?}",
        error_response_fields(&batches[0])
    );
    assert_eq!(
        wire::error_code(&batches[1]),
        None,
        "row setup: {:?}",
        error_response_fields(&batches[1])
    );
    assert_eq!(batches[2].first().map(|(tag, _)| *tag), Some(b'1'));
    let described = &batches[3];
    assert_eq!(
        wire::error_code(described),
        None,
        "Describe: {:?}",
        error_response_fields(described)
    );
    let result = described
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("prepared result RowDescription");
    assert_eq!(wire::parse_row_description(&result.1)[0].type_oid, 23);
    let first_execution = &batches[4];
    assert_eq!(
        wire::error_code(first_execution),
        None,
        "first Execute: {:?}",
        error_response_fields(first_execution)
    );
    assert_eq!(
        wire::data_rows(first_execution),
        vec![vec![Some("7".to_owned())]]
    );
    for (index, label) in [
        (5, "drop"),
        (6, "replacement table"),
        (7, "replacement row"),
    ] {
        assert_eq!(
            wire::error_code(&batches[index]),
            None,
            "{label}: {:?}",
            error_response_fields(&batches[index])
        );
    }
    let changed = &batches[8];
    assert_eq!(wire::error_code(changed).as_deref(), Some("0A000"));
    assert!(error_response_fields(changed).iter().any(
        |(kind, message)| *kind == 'M' && message == "cached plan must not change result type"
    ));
    assert!(!changed.iter().any(|(tag, _)| matches!(*tag, b'D' | b'C')));
    assert_eq!(wire::error_code(&batches[9]), None);
    assert_eq!(
        wire::data_rows(&batches[9]),
        vec![vec![Some("42".to_owned())]]
    );
}

#[test]
fn should_reject_result_type_change_after_bind_before_execute() {
    // Arrange
    let statement = "issue_904_bound_result_type";
    let portal = "issue_904_bound_result_type_portal";
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(
            "CREATE TABLE issue_904_bound_result (id INT PRIMARY KEY, value INT)",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "INSERT INTO issue_904_bound_result VALUES (1, 7)",
        )]),
        Step::ParseFlush(wire::parse_frame(
            statement,
            "SELECT value FROM issue_904_bound_result WHERE id = 1",
        )),
        Step::ThroughReady(vec![
            wire::describe_statement_frame(statement),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame("BEGIN")]),
        Step::ThroughReady(vec![
            wire::bind_frame(portal, statement, &[]),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "ALTER TABLE issue_904_bound_result ALTER COLUMN value TYPE TEXT USING value::text",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "UPDATE issue_904_bound_result SET value = 'seven' WHERE id = 1",
        )]),
        Step::ThroughReady(vec![wire::execute_frame(portal), wire::sync_frame()]),
        Step::ThroughReady(vec![wire::simple_query_frame("ROLLBACK")]),
        Step::ThroughReady(vec![wire::simple_query_frame("SELECT 42 AS recovery")]),
    ];

    // Act
    let batches = run_script("issue-904-bound-result-type-change", steps);

    // Assert
    for (index, label) in [(0, "table setup"), (1, "row setup"), (4, "begin")] {
        assert_eq!(
            wire::error_code(&batches[index]),
            None,
            "{label}: {:?}",
            error_response_fields(&batches[index])
        );
    }
    assert_eq!(batches[2].first().map(|(tag, _)| *tag), Some(b'1'));
    let described = &batches[3];
    let row_description = described
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("prepared result RowDescription");
    assert_eq!(
        wire::parse_row_description(&row_description.1)[0].type_oid,
        23
    );
    assert_eq!(
        batches[5].first().map(|(tag, _)| *tag),
        Some(b'2'),
        "BindComplete before DDL"
    );
    assert_eq!(
        wire::error_code(&batches[6]),
        None,
        "alter: {:?}",
        error_response_fields(&batches[6])
    );
    assert_eq!(
        wire::error_code(&batches[7]),
        None,
        "update: {:?}",
        error_response_fields(&batches[7])
    );
    let changed = &batches[8];
    assert_eq!(wire::error_code(changed).as_deref(), Some("0A000"));
    assert!(error_response_fields(changed).iter().any(
        |(kind, message)| *kind == 'M' && message == "cached plan must not change result type"
    ));
    assert!(!changed.iter().any(|(tag, _)| matches!(*tag, b'D' | b'C')));
    assert_eq!(
        wire::error_code(&batches[9]),
        None,
        "rollback: {:?}",
        error_response_fields(&batches[9])
    );
    assert_eq!(wire::error_code(&batches[10]), None);
    assert_eq!(
        wire::data_rows(&batches[10]),
        vec![vec![Some("42".to_owned())]]
    );
}

#[test]
fn should_restore_prepared_resolution_given_rolled_back_catalog_ddl_when_a_statement_is_reused() {
    // Arrange
    let statement = "issue_904_rollback_result_type";
    let portal_before = "issue_904_rollback_before";
    let portal_after = "issue_904_rollback_after";
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(
            "CREATE TABLE issue_904_rollback_result (id INT PRIMARY KEY, value INT)",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "INSERT INTO issue_904_rollback_result VALUES (1, 7)",
        )]),
        Step::ParseFlush(wire::parse_frame(
            statement,
            "SELECT value FROM issue_904_rollback_result WHERE id = 1",
        )),
        Step::ThroughReady(vec![
            wire::describe_statement_frame(statement),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame(portal_before, statement, &[]),
            wire::execute_frame(portal_before),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame("BEGIN")]),
        Step::ThroughReady(vec![wire::simple_query_frame("SAVEPOINT before_retype")]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "ALTER TABLE issue_904_rollback_result ALTER COLUMN value TYPE TEXT USING value::text",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "ROLLBACK TO SAVEPOINT before_retype",
        )]),
        Step::ThroughReady(vec![
            wire::bind_frame(portal_after, statement, &[]),
            wire::describe_portal_frame(portal_after),
            wire::execute_frame(portal_after),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame("COMMIT")]),
    ];

    // Act
    let batches = run_script("issue-904-prepared-result-type-rollback", steps);

    // Assert
    assert_rollback_restores_prepared_resolution(&batches);
}

fn assert_rollback_restores_prepared_resolution(batches: &[Vec<(u8, Vec<u8>)>]) {
    assert_eq!(
        wire::error_code(&batches[0]),
        None,
        "table setup: {:?}",
        error_response_fields(&batches[0])
    );
    assert_eq!(
        wire::error_code(&batches[1]),
        None,
        "row setup: {:?}",
        error_response_fields(&batches[1])
    );
    assert_eq!(batches[2].first().map(|(tag, _)| *tag), Some(b'1'));
    let described = &batches[3];
    assert_eq!(
        wire::error_code(described),
        None,
        "Describe: {:?}",
        error_response_fields(described)
    );
    let result = described
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("prepared result RowDescription");
    assert_eq!(wire::parse_row_description(&result.1)[0].type_oid, 23);
    assert_eq!(
        wire::error_code(&batches[4]),
        None,
        "initial Execute: {:?}",
        error_response_fields(&batches[4])
    );
    assert_eq!(
        wire::data_rows(&batches[4]),
        vec![vec![Some("7".to_owned())]]
    );
    assert_eq!(
        wire::error_code(&batches[5]),
        None,
        "begin: {:?}",
        error_response_fields(&batches[5])
    );
    for (index, label) in [(6, "savepoint"), (7, "alter"), (8, "catalog rollback")] {
        assert_eq!(
            wire::error_code(&batches[index]),
            None,
            "{label}: {:?}",
            error_response_fields(&batches[index])
        );
    }
    let after_rollback = &batches[9];
    assert_eq!(
        wire::error_code(after_rollback),
        None,
        "reused Execute: {:?}",
        error_response_fields(after_rollback)
    );
    let restored = after_rollback
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("restored portal RowDescription");
    assert_eq!(wire::parse_row_description(&restored.1)[0].type_oid, 23);
    assert_eq!(
        wire::data_rows(after_rollback),
        vec![vec![Some("7".to_owned())]]
    );
    assert_eq!(
        wire::error_code(&batches[10]),
        None,
        "commit: {:?}",
        error_response_fields(&batches[10])
    );
}

fn prisma_namespace_preflight_steps() -> Vec<Step> {
    let direct = "SELECT nspname, nspname = $1 AS found \
                  FROM pg_namespace WHERE nspname = $1";
    let prisma_preflight = "SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1), \
                            version(), \
                            current_setting('server_version_num')::integer AS numeric_version;";
    let prisma_namespace_discovery = "SELECT tbl.relname AS table_name, \
        namespace.nspname AS table_namespace FROM pg_class AS tbl \
        INNER JOIN pg_namespace AS namespace ON namespace.oid = tbl.relnamespace \
        WHERE tbl.relkind = 'r' AND namespace.nspname = ANY ($1)";
    vec![
        Step::ThroughReady(vec![
            wire::parse_frame("namespace_direct", direct),
            wire::describe_statement_frame("namespace_direct"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame_with_formats(
                "namespace_direct_text",
                "namespace_direct",
                &[0],
                &[Some(b"public")],
                &[],
            ),
            wire::describe_portal_frame("namespace_direct_text"),
            wire::execute_frame("namespace_direct_text"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame_with_formats(
                "namespace_direct_binary",
                "namespace_direct",
                &[1],
                &[Some(b"cassie_missing_schema")],
                &[],
            ),
            wire::describe_portal_frame("namespace_direct_binary"),
            wire::execute_frame("namespace_direct_binary"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::parse_frame("prisma_preflight", prisma_preflight),
            wire::describe_statement_frame("prisma_preflight"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame_with_formats(
                "prisma_preflight_text",
                "prisma_preflight",
                &[0],
                &[Some(b"public")],
                &[],
            ),
            wire::describe_portal_frame("prisma_preflight_text"),
            wire::execute_frame("prisma_preflight_text"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame_with_formats(
                "prisma_preflight_binary",
                "prisma_preflight",
                &[1],
                &[Some(b"cassie_missing_schema")],
                &[],
            ),
            wire::describe_portal_frame("prisma_preflight_binary"),
            wire::execute_frame("prisma_preflight_binary"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "CREATE TABLE \"PrismaPreflightModel\" (\
               \"id\" INTEGER NOT NULL, \
               CONSTRAINT \"PrismaPreflightModel_pkey\" PRIMARY KEY (\"id\"));",
        )]),
        Step::ThroughReady(vec![
            wire::parse_frame("prisma_namespace_discovery", prisma_namespace_discovery),
            wire::describe_statement_frame("prisma_namespace_discovery"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame(
                "prisma_namespace_discovery_portal",
                "prisma_namespace_discovery",
                &[r#"{"public"}"#],
            ),
            wire::describe_portal_frame("prisma_namespace_discovery_portal"),
            wire::execute_frame("prisma_namespace_discovery_portal"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::parse_frame("ambiguous_parameter", "SELECT $1 IS NULL"),
            wire::describe_statement_frame("ambiguous_parameter"),
            wire::sync_frame(),
        ]),
    ]
}

fn assert_namespace_migration_discovery(
    parse_frames: &[(u8, Vec<u8>)],
    bind_frames: &[(u8, Vec<u8>)],
) {
    assert_eq!(
        wire::error_code(parse_frames),
        None,
        "namespace discovery Parse"
    );
    let parameters = parse_frames
        .iter()
        .find(|(tag, _)| *tag == b't')
        .expect("namespace discovery ParameterDescription");
    assert_eq!(wire::parse_parameter_description(&parameters.1), vec![1003]);
    let description = parse_frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("namespace discovery RowDescription");
    // pg_class.relname is text; pg_namespace.nspname is name.
    assert_eq!(
        wire::parse_row_description(&description.1)
            .iter()
            .map(|column| column.type_oid)
            .collect::<Vec<_>>(),
        [25, 19]
    );
    assert_eq!(
        wire::error_code(bind_frames),
        None,
        "namespace discovery Bind"
    );
    assert!(wire::data_rows(bind_frames).contains(&vec![
        Some("PrismaPreflightModel".to_owned()),
        Some("public".to_owned()),
    ]));
}

#[test]
fn should_infer_prisma_namespace_discovery_parameter_type() {
    // Arrange
    let steps = prisma_namespace_preflight_steps();

    // Act
    let batches = run_script("prisma-namespace-preflight", steps);

    // Assert
    for (index, label) in [(0, "direct Parse"), (3, "Prisma preflight Parse")] {
        let frames = &batches[index];
        assert_eq!(wire::error_code(frames), None, "{label}: {frames:?}");
        let parameters = frames
            .iter()
            .find(|(tag, _)| *tag == b't')
            .expect("ParameterDescription");
        assert_eq!(wire::parse_parameter_description(&parameters.1), [19]);
    }
    let direct_description = batches[0]
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("direct result description");
    assert_eq!(
        wire::parse_row_description(&direct_description.1)
            .iter()
            .map(|column| column.type_oid)
            .collect::<Vec<_>>(),
        [19, 16]
    );
    let preflight_description = batches[3]
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("Prisma preflight result description");
    assert_eq!(
        wire::parse_row_description(&preflight_description.1)
            .iter()
            .map(|column| column.type_oid)
            .collect::<Vec<_>>(),
        [16, 25, 23]
    );
    assert_eq!(
        wire::data_rows(&batches[1]),
        vec![vec![Some("public".to_owned()), Some("t".to_owned())]]
    );
    assert_eq!(
        wire::error_code(&batches[2]),
        None,
        "direct binary Bind for an absent schema should complete successfully"
    );
    assert_eq!(
        wire::data_rows(&batches[2]),
        Vec::<Vec<Option<String>>>::new(),
        "direct binary Bind for an absent schema should return no rows"
    );
    for (index, expected_exists) in [(4, "t"), (5, "f")] {
        assert_eq!(wire::error_code(&batches[index]), None, "batch {index}");
        let rows = wire::data_rows(&batches[index]);
        assert_eq!(rows.len(), 1, "preflight row for batch {index}");
        assert_eq!(rows[0][0].as_deref(), Some(expected_exists));
        assert!(
            rows[0][1]
                .as_deref()
                .is_some_and(|version| version.starts_with("PostgreSQL 16.0 compatible Cassie "))
        );
        assert_eq!(rows[0][2].as_deref(), Some("160000"));
    }
    assert_eq!(wire::error_code(&batches[6]), None, "one-model migration");
    assert_namespace_migration_discovery(&batches[7], &batches[8]);
    assert_eq!(wire::error_code(&batches[9]).as_deref(), Some("42P18"));
}
