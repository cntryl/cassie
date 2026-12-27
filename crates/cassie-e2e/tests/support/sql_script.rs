//! SQL scripts with the answer that each statement should give, run over the
//! `PostgreSQL` wire protocol against a fresh in-memory server.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

/// Ends a statement that never answers. No right answer waits for it to pass.
const HANG_GUARD: Duration = Duration::from_secs(20);
/// Shorter than the hang guard, so that a stuck statement answers with `57014`.
const STATEMENT_DEADLINE_MS: u64 = 8_000;
/// Time between two looks at whether a statement waits or has answered.
const LOOK_INTERVAL: Duration = Duration::from_millis(2);
const FIRST_SESSION: &str = "a";

/// One statement and the answer that it should give. The expectations are
/// written in the order in which the server sends them: parameter types,
/// columns, rows, then the command tag or the error.
#[derive(Debug, Clone)]
pub struct Step {
    session: &'static str,
    role: &'static str,
    database: &'static str,
    sql: String,
    message: Message,
    copy_input: Vec<u8>,
    details: Vec<Detail>,
    error_fields: Vec<char>,
    expected: Expected,
    accepted_error: Option<String>,
}

#[derive(Debug, Clone)]
enum Message {
    Simple,
    /// Sent, but answered in a later step because the statement has to wait.
    Waiting,
    /// The answer to the statement that this session sent before.
    Answer,
    Extended(Prepared),
}

#[derive(Debug, Clone, Default)]
struct Prepared {
    declared_types: Vec<i32>,
    parameters: Vec<Option<Vec<u8>>>,
    parameter_format: i16,
    max_rows: i32,
}

/// A part of the answer that is read only when the step expects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    ParameterTypes,
    ColumnNames,
    ColumnTypes,
    Notices,
}

/// Rows are written as `1|two|NULL`.
#[derive(Debug, Clone)]
enum Expected {
    Lines(Vec<String>),
    AnythingButAnError,
}

#[derive(Debug, Default)]
struct Answer {
    lines: Vec<String>,
    /// Message of the error, for the report only.
    message: Option<String>,
    /// The session cannot run another statement.
    ended: bool,
}

/// A statement of the first session.
#[must_use]
pub fn sql(text: &str) -> Step {
    on(FIRST_SESSION, text)
}

/// A statement of the named session, which connects when it is first used.
#[must_use]
pub fn on(session: &'static str, text: &str) -> Step {
    Step {
        session,
        role: "root",
        database: "postgres",
        sql: text.to_owned(),
        message: Message::Simple,
        copy_input: Vec::new(),
        details: Vec::new(),
        error_fields: Vec::new(),
        expected: Expected::Lines(Vec::new()),
        accepted_error: None,
    }
}

/// The answer to the statement that the named session sent with
/// [`Step::waits`].
#[must_use]
pub fn answer_of(session: &'static str) -> Step {
    let mut step = on(session, &format!("the answer of session {session}"));
    step.message = Message::Answer;
    step
}

impl Step {
    /// Connects the session to this database.
    #[must_use]
    pub fn in_database(mut self, database: &'static str) -> Self {
        self.database = database;
        self
    }

    /// Connects the session as this role, made by [`Database::add_login`].
    #[must_use]
    pub fn logged_in_as(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }

    /// Expects the statement to wait for another transaction. The script goes
    /// on once it does, and reads its answer with [`answer_of`].
    #[must_use]
    pub fn waits(mut self) -> Self {
        self.message = Message::Waiting;
        self
    }

    /// Expects these rows, in this order.
    #[must_use]
    pub fn returns(self, rows: &[&str]) -> Self {
        rows.iter()
            .fold(self, |step, row| step.expect((*row).to_owned()))
    }

    /// Expects no rows.
    #[must_use]
    pub fn returns_nothing(self) -> Self {
        self.returns(&[])
    }

    /// Expects the command tag of a statement that returns no rows.
    #[must_use]
    pub fn completes(self, tag: &str) -> Self {
        self.expect(tag.to_owned())
    }

    /// Expects any answer except an error.
    #[must_use]
    pub fn succeeds(mut self) -> Self {
        self.expected = Expected::AnythingButAnError;
        self
    }

    /// Expects an error with this SQLSTATE.
    #[must_use]
    pub fn fails(self, sqlstate: &str) -> Self {
        self.expect(format!("ERROR {sqlstate}"))
    }

    /// Accepts an error with this SQLSTATE in place of the expected answer.
    #[must_use]
    pub fn or_fails(mut self, sqlstate: &str) -> Self {
        self.accepted_error = Some(format!("ERROR {sqlstate}"));
        self
    }

    /// Expects an error field, by its letter in the protocol.
    #[must_use]
    pub fn with_error_field(mut self, field: char, value: &str) -> Self {
        self.error_fields.push(field);
        self.expect(error_field_line(field, value))
    }

    /// Expects this notice or warning, as `NOTICE 00000: message`.
    #[must_use]
    pub fn notifies(self, notice: &str) -> Self {
        self.checks_notices().expect(notice.to_owned())
    }

    /// Includes notices and warnings in the response comparison.
    #[must_use]
    pub fn checks_notices(mut self) -> Self {
        self.details.push(Detail::Notices);
        self
    }

    /// Expects these column names in the row description.
    #[must_use]
    pub fn names(self, names: &[&str]) -> Self {
        self.header(Detail::ColumnNames, format!("columns {}", names.join(", ")))
    }

    /// Expects these type OIDs in the row description.
    #[must_use]
    pub fn types(self, oids: &[i32]) -> Self {
        self.header(Detail::ColumnTypes, format!("column types {oids:?}"))
    }

    /// Expects these type OIDs for the parameters of the prepared statement.
    #[must_use]
    pub fn parameter_types(mut self, oids: &[i32]) -> Self {
        self.prepared();
        self.header(Detail::ParameterTypes, format!("parameter types {oids:?}"))
    }

    /// Sends the statement through `Parse` and `Bind` with these text values.
    #[must_use]
    pub fn bind(mut self, values: &[&str]) -> Self {
        self.prepared().parameters = values
            .iter()
            .map(|value| Some(value.as_bytes().to_vec()))
            .collect();
        self
    }

    /// Sends the statement with parameters in the binary format.
    #[must_use]
    pub fn bind_binary(mut self, values: &[&[u8]]) -> Self {
        let prepared = self.prepared();
        prepared.parameters = values.iter().map(|value| Some(value.to_vec())).collect();
        prepared.parameter_format = 1;
        self
    }

    /// Declares the parameter types in `Parse`.
    #[must_use]
    pub fn declare(mut self, oids: &[i32]) -> Self {
        self.prepared().declared_types = oids.to_vec();
        self
    }

    /// Reads only the first page of the result, as a client with a fetch size.
    #[must_use]
    pub fn first_page(mut self, rows: i32) -> Self {
        self.prepared().max_rows = rows;
        self
    }

    /// Answers `COPY ... FROM STDIN` with this data.
    #[must_use]
    pub fn copy_input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.copy_input = input.into();
        self
    }

    /// Puts a line that describes the result where the server sends it, before
    /// the rows, whatever the order of the calls that build the step.
    fn header(mut self, detail: Detail, line: String) -> Self {
        let position = self.details.iter().filter(|other| **other < detail).count();
        self.details.push(detail);
        match &mut self.expected {
            Expected::Lines(lines) => lines.insert(position.min(lines.len()), line),
            Expected::AnythingButAnError => self.expected = Expected::Lines(vec![line]),
        }
        self
    }

    fn expect(mut self, line: String) -> Self {
        match &mut self.expected {
            Expected::Lines(lines) => lines.push(line),
            Expected::AnythingButAnError => self.expected = Expected::Lines(vec![line]),
        }
        self
    }

    fn prepared(&mut self) -> &mut Prepared {
        if !matches!(self.message, Message::Extended(_)) {
            self.message = Message::Extended(Prepared::default());
        }
        match &mut self.message {
            Message::Extended(prepared) => prepared,
            _ => unreachable!("the message was made extended above"),
        }
    }

    fn frames(&self) -> Vec<Vec<u8>> {
        match &self.message {
            Message::Answer => Vec::new(),
            Message::Simple | Message::Waiting => vec![wire::simple_query_frame(&self.sql)],
            Message::Extended(prepared) => {
                let values = prepared
                    .parameters
                    .iter()
                    .map(Option::as_deref)
                    .collect::<Vec<_>>();
                vec![
                    wire::parse_frame_with_types("", &self.sql, &prepared.declared_types),
                    wire::describe_statement_frame(""),
                    wire::bind_frame_with_formats(
                        "",
                        "",
                        &[prepared.parameter_format],
                        &values,
                        &[],
                    ),
                    wire::execute_limited_frame("", prepared.max_rows),
                    wire::sync_frame(),
                ]
            }
        }
    }

    /// Adds the parts of a server message that this step looks at.
    fn read(&self, tag: u8, payload: &[u8], answer: &mut Answer) {
        match tag {
            b't' if self.reads(Detail::ParameterTypes) => {
                let oids = wire::parse_parameter_description(payload);
                answer.lines.push(format!("parameter types {oids:?}"));
            }
            b'T' => {
                let columns = wire::parse_row_description(payload);
                if self.reads(Detail::ColumnNames) {
                    let names = columns.iter().map(|column| column.name.as_str());
                    answer
                        .lines
                        .push(format!("columns {}", names.collect::<Vec<_>>().join(", ")));
                }
                if self.reads(Detail::ColumnTypes) {
                    let oids = columns.iter().map(|column| column.type_oid);
                    answer
                        .lines
                        .push(format!("column types {:?}", oids.collect::<Vec<_>>()));
                }
            }
            b'D' => answer.lines.push(
                wire::parse_data_row(payload)
                    .into_iter()
                    .map(|value| value.unwrap_or_else(|| "NULL".to_owned()))
                    .collect::<Vec<_>>()
                    .join("|"),
            ),
            b'd' => answer.lines.extend(
                String::from_utf8_lossy(payload)
                    .trim_end_matches('\n')
                    .split('\n')
                    .map(str::to_owned),
            ),
            b'N' if self.reads(Detail::Notices) => {
                let field = |wanted| error_field(payload, wanted).unwrap_or_default();
                answer
                    .lines
                    .push(format!("{} {}: {}", field('S'), field('C'), field('M')));
            }
            b'E' => {
                let code = error_field(payload, 'C').unwrap_or_default();
                answer.lines.push(format!("ERROR {code}"));
                answer.message = error_field(payload, 'M');
                for field in &self.error_fields {
                    let value = error_field(payload, *field);
                    answer
                        .lines
                        .push(error_field_line(*field, value.as_deref().unwrap_or("none")));
                }
            }
            _ => {}
        }
    }

    fn reads(&self, detail: Detail) -> bool {
        self.details.contains(&detail)
    }

    fn accepts(&self, answer: &Answer) -> bool {
        if self.accepted_error.is_some() && self.accepted_error.as_ref() == answer.lines.last() {
            return true;
        }
        match &self.expected {
            Expected::Lines(lines) => *lines == answer.lines,
            Expected::AnythingButAnError => answer.message.is_none() && !answer.ended,
        }
    }

    fn report(&self, answer: &Answer) -> String {
        let shown = |lines: &[String]| match lines {
            [] => "nothing".to_owned(),
            lines => lines.join("\n            "),
        };
        let expected = match &self.expected {
            Expected::Lines(lines) => shown(lines),
            Expected::AnythingButAnError => "no error".to_owned(),
        };
        let expected = match &self.accepted_error {
            Some(error) => format!("{expected} or {error}"),
            None => expected,
        };
        let answered = shown(&answer.lines);
        let message = answer.message.as_deref().unwrap_or_default();
        format!(
            "\n{}\n  expected  {expected}\n  answered  {answered} {message}\n",
            self.sql
        )
    }
}

fn error_field(payload: &[u8], wanted: char) -> Option<String> {
    wire::parse_error_fields(payload)
        .into_iter()
        .find(|(field, _)| *field == wanted)
        .map(|(_, value)| value)
}

fn error_field_line(field: char, value: &str) -> String {
    format!("error field {field}: {value}")
}

struct Session {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    waits: bool,
}

impl Session {
    async fn connect(address: SocketAddr, step: &Step) -> Self {
        let socket = TcpStream::connect(address).await.expect("connect");
        let (mut reader, mut writer) = socket.into_split();
        let password = crate::support_sql::test_root_password();
        wire::complete_startup_as(&mut reader, &mut writer, step.role, step.database, password)
            .await;
        Self {
            reader,
            writer,
            waits: false,
        }
    }

    async fn frame(&mut self) -> io::Result<(u8, Vec<u8>)> {
        let tag = self.reader.read_u8().await?;
        let length = self.reader.read_i32().await?;
        let length = usize::try_from(length - 4).map_err(io::Error::other)?;
        let mut payload = vec![0; length];
        self.reader.read_exact(&mut payload).await?;
        Ok((tag, payload))
    }

    /// Reads through `ReadyForQuery`, or to the end of the connection.
    async fn read_answer(&mut self, step: &Step, answer: &mut Answer) -> io::Result<()> {
        let mut returns_rows = false;
        loop {
            let (tag, payload) = self.frame().await?;
            match tag {
                b'Z' => return Ok(()),
                b'G' => self.send_copy(step).await,
                b'C' if !returns_rows => {
                    let tag = payload.strip_suffix(b"\0").unwrap_or(&payload);
                    answer.lines.push(String::from_utf8_lossy(tag).into_owned());
                }
                _ => step.read(tag, &payload, answer),
            }
            returns_rows = match tag {
                b'T' | b'H' => true,
                b'C' | b's' => false,
                _ => returns_rows,
            };
        }
    }

    async fn answer(&mut self, step: &Step) -> Answer {
        let mut answer = Answer::default();
        let read = tokio::time::timeout(HANG_GUARD, self.read_answer(step, &mut answer)).await;
        let ending = match read {
            Ok(Ok(())) => return answer,
            Ok(Err(_)) => "the server closed the connection",
            Err(_) => "no answer",
        };
        answer.lines.push(ending.to_owned());
        answer.ended = true;
        answer
    }

    /// Sends the data of a `COPY` whose write is expected to wait.
    async fn send_waiting_copy(&mut self, step: &Step) {
        if !step.copy_input.is_empty() {
            let (tag, _) = wire::read_wire_frame(&mut self.reader).await;
            assert_eq!(tag, b'G', "COPY did not ask for its data");
            self.send_copy(step).await;
        }
    }

    async fn send_copy(&mut self, step: &Step) {
        let data = wire::copy_data_frame(&step.copy_input);
        wire::write_frames(&mut self.writer, vec![data, wire::copy_done_frame()]).await;
    }

    /// Returns once the statement that was just sent waits beside `others`, or
    /// `false` once it has answered without waiting.
    async fn begins_to_wait(&mut self, cassie: &Cassie, others: usize) -> bool {
        loop {
            let waiting = cassie.metrics()["transactions"]["unique_waiters"].as_u64();
            if waiting > u64::try_from(others).ok() {
                return true;
            }
            let mut first_byte = [0];
            let answer = self.reader.peek(&mut first_byte);
            if tokio::time::timeout(LOOK_INTERVAL, answer).await.is_ok() {
                return false;
            }
        }
    }
}

/// A fresh in-memory server with the sessions of one test.
pub struct Database {
    cassie: Cassie,
    /// Taken when the test ends, so that a stuck statement cannot hold it up.
    runtime: Option<tokio::runtime::Runtime>,
    server: wire::PgwireServer,
    sessions: BTreeMap<&'static str, Session>,
}

impl Database {
    /// Starts a server and runs `setup` in its first session.
    ///
    /// # Panics
    /// Panics if the server does not start or a statement of `setup` fails, so
    /// that a broken fixture is not taken for the behavior under test.
    #[must_use]
    pub fn with(setup: &[&str]) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("script runtime");
        let mut config =
            crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        config.limits.query_timeout_ms = STATEMENT_DEADLINE_MS;
        let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory server");
        cassie.startup().expect("server startup");
        let server = runtime.block_on(wire::spawn_server(cassie.clone()));
        let mut database = Self {
            cassie,
            runtime: Some(runtime),
            server,
            sessions: BTreeMap::new(),
        };
        for statement in setup {
            let failure = database.differences(&[sql(statement).succeeds()]);
            assert!(failure.is_empty(), "the setup failed: {failure}");
        }
        database
    }

    /// Creates a role that [`Step::logged_in_as`] can log in with.
    ///
    /// # Panics
    /// Panics if the role cannot be created.
    pub fn add_login(&mut self, role: &str) {
        let password = crate::support_sql::test_root_password();
        let statement = format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'");
        let failure = self.differences(&[sql(&statement).succeeds()]);
        assert!(failure.is_empty(), "the role {role} was not created");
    }

    /// Runs `script` in order and describes each answer that is not the
    /// expected one. An empty text means that every answer was right.
    pub fn differences(&mut self, script: &[Step]) -> String {
        let mut report = String::new();
        for step in script {
            let answer = self.run(step);
            if !step.accepts(&answer) {
                report.push_str(&step.report(&answer));
            }
            if answer.ended {
                let _ = write!(report, "\nThe rest of the script did not run.\n");
                break;
            }
        }
        report
    }

    fn run(&mut self, step: &Step) -> Answer {
        let Self {
            cassie,
            runtime,
            server,
            sessions,
        } = self;
        let runtime = runtime.as_ref().expect("runtime of a running test");
        runtime.block_on(async {
            if !sessions.contains_key(step.session) {
                let session = Session::connect(server.addr, step).await;
                sessions.insert(step.session, session);
            }
            let others = sessions.values().filter(|session| session.waits).count();
            let session = sessions.get_mut(step.session).expect("open session");
            wire::write_frames(&mut session.writer, step.frames()).await;
            if matches!(step.message, Message::Waiting) {
                session.send_waiting_copy(step).await;
                session.waits = session.begins_to_wait(cassie, others).await;
                return Answer::default();
            }
            session.waits = false;
            session.answer(step).await
        })
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
