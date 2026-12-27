//! Several live pgwire connections to one ephemeral server, for cross-session cache contracts.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, CassieRuntimeLimits, ExecutionResultCacheEnabled};
use std::future::Future;
use std::time::Duration;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::TcpStream;

pub type Frames = Vec<(u8, Vec<u8>)>;
pub type Rows = Vec<Vec<Option<String>>>;

/// Rows written as `first:second` separated by spaces.
#[must_use]
pub fn text_rows(text: &str) -> Rows {
    text.split(' ')
        .map(|row| row.split(':').map(|value| Some(value.to_owned())).collect())
        .collect()
}

pub struct WireSession {
    reader: ReadHalf<TcpStream>,
    writer: WriteHalf<TcpStream>,
}

impl WireSession {
    /// Runs one simple-query message and returns its frames through `ReadyForQuery`.
    pub async fn frames(&mut self, sql: &str) -> Frames {
        wire::write_frames(&mut self.writer, vec![wire::simple_query_frame(sql)]).await;
        wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(10)).await
    }

    /// Sends `frames` and returns the answers through `ReadyForQuery`.
    pub async fn exchange(&mut self, frames: Vec<Vec<u8>>) -> Frames {
        wire::write_frames(&mut self.writer, frames).await;
        wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(10)).await
    }

    /// The SQLSTATE that preparing and describing `sql` reports, if any.
    pub async fn prepare_error(&mut self, sql: &str) -> Option<String> {
        wire::write_frames(
            &mut self.writer,
            vec![
                wire::parse_frame("", sql),
                wire::describe_statement_frame(""),
                wire::sync_frame(),
            ],
        )
        .await;
        let frames =
            wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(10)).await;
        wire::error_code(&frames)
    }

    /// # Panics
    /// Panics if any statement in the message reports an error.
    pub async fn rows(&mut self, sql: &str) -> Rows {
        let frames = self.frames(sql).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
        wire::data_rows(&frames)
    }

    /// Creates a role that logs in with the test password. A failure does not
    /// print the statement, which holds the password.
    ///
    /// # Panics
    /// Panics if the role cannot be created.
    pub async fn create_login_role(&mut self, role: &str) {
        let password = crate::support_sql::test_root_password();
        let frames = self
            .frames(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
            .await;
        assert_eq!(wire::error_code(&frames), None, "create the role {role}");
    }

    /// Runs one unnamed extended-protocol statement with text parameters.
    ///
    /// # Panics
    /// Panics if the statement reports an error.
    pub async fn extended_rows(&mut self, sql: &str, parameters: &[&str]) -> Rows {
        wire::write_frames(
            &mut self.writer,
            vec![
                wire::parse_frame("", sql),
                wire::bind_frame("", "", parameters),
                wire::describe_portal_frame(""),
                wire::execute_frame(""),
                wire::sync_frame(),
            ],
        )
        .await;
        let frames =
            wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(10)).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
        wire::data_rows(&frames)
    }

    /// Parses one statement with the declared parameter types, describes it and
    /// runs it with text parameters. Returns the described types and the rows.
    ///
    /// # Panics
    /// Panics if the statement reports an error.
    pub async fn described_rows(
        &mut self,
        sql: &str,
        declared: &[i32],
        parameters: &[&str],
    ) -> (Vec<i32>, Rows) {
        wire::write_frames(
            &mut self.writer,
            vec![
                wire::parse_frame_with_types("", sql, declared),
                wire::describe_statement_frame(""),
                wire::bind_frame("", "", parameters),
                wire::execute_frame(""),
                wire::sync_frame(),
            ],
        )
        .await;
        let frames =
            wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(10)).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
        let described = frames
            .iter()
            .find(|(tag, _)| *tag == b't')
            .map(|(_, payload)| wire::parse_parameter_description(payload))
            .expect("ParameterDescription");
        (described, wire::data_rows(&frames))
    }
}

pub struct WireFixture {
    pub cassie: Cassie,
    server: wire::PgwireServer,
}

impl WireFixture {
    /// # Panics
    /// Panics if the connection cannot be established.
    pub async fn connect(&self) -> WireSession {
        let socket = TcpStream::connect(self.server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        WireSession { reader, writer }
    }

    /// # Panics
    /// Panics if the role cannot log in to the default database.
    pub async fn connect_as(&self, user: &str, password: &str) -> WireSession {
        let socket = TcpStream::connect(self.server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup_as(&mut reader, &mut writer, user, "postgres", password).await;
        WireSession { reader, writer }
    }

    /// # Panics
    /// Panics if the counter is absent.
    #[must_use]
    pub fn result_cache(&self, field: &str) -> u64 {
        self.cassie.metrics()["execution_result_cache"][field]
            .as_u64()
            .expect("result cache counter")
    }

    #[must_use]
    pub fn bypasses(&self, reason: &str) -> u64 {
        self.cassie.metrics()["execution_result_cache"]["bypass_reasons"][reason]
            .as_u64()
            .unwrap_or(0)
    }
}

/// Runs `scenario` against an in-memory server with result caching enabled.
///
/// # Panics
/// Panics if the fixture cannot start.
pub fn with_wire_fixture<Scenario, Running, Output>(scenario: Scenario) -> Output
where
    Scenario: FnOnce(WireFixture) -> Running,
    Running: Future<Output = Output>,
{
    with_wire_fixture_result_cache(ExecutionResultCacheEnabled::enabled(), scenario)
}

/// Runs `scenario` against an in-memory server with the requested result cache mode.
///
/// # Panics
/// Panics if the fixture cannot start.
pub fn with_wire_fixture_result_cache<Scenario, Running, Output>(
    execution_result_cache_enabled: ExecutionResultCacheEnabled,
    scenario: Scenario,
) -> Output
where
    Scenario: FnOnce(WireFixture) -> Running,
    Running: Future<Output = Output>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire fixture runtime");
    runtime.block_on(async {
        let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig {
            limits: CassieRuntimeLimits {
                execution_result_cache_enabled,
                ..CassieRuntimeLimits::default()
            },
            ..CassieRuntimeConfig::default()
        });
        let cassie = Cassie::new_in_memory_with_config(config).expect("ephemeral wire fixture");
        cassie.startup().expect("wire fixture startup");
        let server = wire::spawn_server(cassie.clone()).await;
        scenario(WireFixture { cassie, server }).await
    })
}
