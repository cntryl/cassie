use super::{
    assert_statement_attributes, export_transport_traces, subscriber_test_lock, text_attributes,
    Arc, AttributeValue, Duration, Shutdown, Span, TcpListener,
};
use cassie::{Cassie, CassieRuntimeConfig};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufStream};
use tokio::net::TcpStream;

#[derive(Clone, Copy)]
struct Parent {
    trace: u128,
    span: u64,
}

impl Parent {
    fn comment(self) -> String {
        format!(
            "/*traceparent='00-{:032x}-{:016x}-01'*/",
            self.trace, self.span
        )
    }

    fn marker(self) -> Vec<u8> {
        parse("_cassie.traceparent", &self.comment())
    }
}

const FIRST: Parent = Parent {
    trace: 0x1111,
    span: 0x1112,
};
const SECOND: Parent = Parent {
    trace: 0x2221,
    span: 0x2222,
};
const UNUSED: Parent = Parent {
    trace: 0x3331,
    span: 0x3332,
};
const INPUT: &str = "private_prepared_trace_fixture";

#[test]
fn should_trace_each_binding_of_one_prepared_statement() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut wire = fixture.connect().await;
        wire.prepare("statement", "SELECT $1::text").await;
        assert_eq!(
            fixture
                .cassie
                .runtime()
                .snapshot()
                .pgwire
                .prepared_statements,
            1
        );
        wire.one_text(FIRST.marker()).await;
        wire.one_text(SECOND.marker()).await;
        wire.default_text().await;
        let malformed = wire
            .cycle(&[UNUSED.marker(), frame(b'B', b"\0"), sync()])
            .await;
        assert_eq!(tags(&malformed), b"1EZ");
        assert!(malformed[1].1.windows(7).any(|field| field == b"C08P01\0"));
        wire.default_text().await;
        let rejected = wire
            .cycle(&[
                UNUSED.marker(),
                parse(
                    "_cassie.traceparent",
                    "SELECT 'private_prepared_trace_fixture'",
                ),
                sync(),
            ])
            .await;
        assert_eq!(tags(&rejected), b"1EZ");
        let diagnostic = String::from_utf8_lossy(&rejected[1].1);
        assert!(diagnostic.contains("C08P01\0"));
        assert!(!diagnostic.contains(INPUT));
        wire.default_text().await;
        wire.one_text(Parent { trace: 0, span: 4 }.marker()).await;
        let interrupted = wire
            .cycle(&[
                UNUSED.marker(),
                frame(b'H', &[]),
                bind("", "statement", Some(INPUT)),
                execute("", 0),
                sync(),
            ])
            .await;
        assert_eq!(tags(&interrupted), b"12DCZ");
        assert_eq!(
            fixture
                .cassie
                .runtime()
                .snapshot()
                .pgwire
                .prepared_statements,
            1
        );
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    assert_parents(
        &exports,
        &[Some(FIRST), Some(SECOND), None, None, None, None, None],
    );
}

#[test]
fn should_trace_only_the_marked_portal_when_executed_out_of_bind_order() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let marked = "private_prepared_trace_fixture_marked";
    let unmarked = "private_prepared_trace_fixture_unmarked";

    // Act
    let (exports, results) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut wire = fixture.connect().await;
        wire.prepare("statement", "SELECT $1::text").await;
        let results = wire
            .cycle(&[
                FIRST.marker(),
                bind("marked", "statement", Some(marked)),
                bind("unmarked", "statement", Some(unmarked)),
                execute("unmarked", 0),
                execute("marked", 0),
                sync(),
            ])
            .await;
        drop(wire);
        fixture.stop().await;
        results
    }));

    // Assert
    assert_eq!(tags(&results), b"122DCDCZ");
    assert_eq!(
        text_rows(&results),
        [unmarked.as_bytes(), marked.as_bytes()]
    );
    assert_parents(&exports, &[None, Some(FIRST)]);
}

#[test]
fn should_keep_the_portal_trace_through_its_terminal_page() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut wire = fixture.connect().await;
        assert_eq!(tags(&wire.cycle(&[frame(b'Q', b"BEGIN\0")]).await), b"CZ");
        wire.prepare("series", "SELECT n FROM generate_series(1, 2) AS s(n)")
            .await;
        let abandoned = wire
            .cycle(&[UNUSED.marker(), bind("abandoned", "series", None), sync()])
            .await;
        assert_eq!(tags(&abandoned), b"12Z");
        let after_sync = wire.cycle(&[execute("abandoned", 0), sync()]).await;
        assert_eq!(tags(&after_sync), b"DDCZ");
        assert_eq!(text_rows(&after_sync), [b"1", b"2"]);

        let first = wire
            .cycle(&[
                FIRST.marker(),
                bind("paged", "series", None),
                execute("paged", 1),
                sync(),
            ])
            .await;
        assert_eq!(tags(&first), b"12DsZ");
        assert_eq!(text_rows(&first), [b"1"]);
        let second = wire
            .cycle(&[frame(b'C', b"Sseries\0"), execute("paged", 1), sync()])
            .await;
        assert_eq!(tags(&second), b"3DsZ");
        assert_eq!(text_rows(&second), [b"2"]);
        let terminal = wire.cycle(&[execute("paged", 1), sync()]).await;
        assert_eq!(tags(&terminal), b"CZ");
        let after = wire.cycle(&[execute("paged", 1), sync()]).await;
        assert_eq!(tags(&after), b"CZ");
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    assert_parents(
        &exports,
        &[None, Some(FIRST), Some(FIRST), Some(FIRST), None],
    );
}

#[test]
fn should_trace_only_the_statement_owned_terminal_writes() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let query = format!(
        "{} SELECT n FROM generate_series(1, 2) AS s(n)\0",
        FIRST.comment()
    );

    // Act
    let (exports, (simple, paged)) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut wire = fixture.connect().await;
        let unowned = wire.cycle(&[frame(b'Q', b"\0")]).await;
        assert_eq!(tags(&unowned), b"IZ");
        let simple = wire.cycle(&[frame(b'Q', query.as_bytes())]).await;
        wire.prepare("series", "SELECT n FROM generate_series(1, 2) AS s(n)")
            .await;
        let paged = wire
            .cycle(&[
                SECOND.marker(),
                bind("paged", "series", None),
                execute("paged", 1),
                frame(b'H', &[]),
                execute("paged", 1),
                execute("paged", 1),
                sync(),
            ])
            .await;
        wire.prepare("empty", "").await;
        let empty = wire
            .cycle(&[bind("empty", "empty", None), execute("empty", 0), sync()])
            .await;
        assert_eq!(tags(&empty), b"2IZ");
        drop(wire);
        fixture.stop().await;
        (simple, paged)
    }));

    // Assert
    assert_eq!(tags(&simple), b"TDDCZ");
    assert_eq!(text_rows(&simple), [b"1", b"2"]);
    assert_eq!(tags(&paged), b"12DsDsCZ");
    assert_eq!(text_rows(&paged), [b"1", b"2"]);
    assert_parents(&exports, &[Some(SECOND), Some(SECOND), Some(SECOND), None]);
    let (responses, statements): (Vec<_>, Vec<_>) = exports
        .iter()
        .partition(|span| span.name == "pgwire.response.write");
    assert_eq!(responses.len(), 5);
    assert_eq!(statements.len(), 5);
    assert_eq!(
        statements
            .iter()
            .copied()
            .map(operation_of)
            .collect::<Vec<_>>(),
        [
            Some("SELECT"),
            Some("SELECT"),
            Some("SELECT"),
            Some("SELECT"),
            None
        ]
    );
    assert_eq!(statements[0].name, "pgwire.simple_query");
    assert_eq!(statements[0].trace_id, FIRST.trace.to_be_bytes());
    assert_eq!(statements[0].parent_span_id, FIRST.span.to_be_bytes());
    for (response, statement) in responses.into_iter().zip(statements) {
        assert_eq!(response.trace_id, statement.trace_id);
        assert_eq!(response.parent_span_id, statement.span_id);
        assert_eq!(
            response.kind,
            opentelemetry_proto::tonic::trace::v1::span::SpanKind::Internal as i32
        );
        assert_eq!(response.attributes.len(), 0);
        assert_eq!(response.events.len(), 0);
    }
}

/// Refs #1614.
#[test]
fn should_trace_only_the_source_reads_of_each_overlapping_simple_query() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let table_a = "private_first_trace_scan";
    let table_b = "private_second_trace_scan";
    let first = format!(
        "{} SELECT n FROM {table_a} WHERE pg_sleep(0::float8) IS NOT NULL AND n + 1 = 12\0",
        FIRST.comment()
    );
    let second = format!("{} SELECT n FROM {table_b}\0", SECOND.comment());

    // Act
    let (exports, (left, right, constant)) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut first_wire = fixture.connect().await;
        let mut second_wire = fixture.connect().await;
        for sql in [
            format!("CREATE TABLE {table_a} (n INT)"),
            format!("CREATE TABLE {table_b} (n INT)"),
            format!("INSERT INTO {table_a} VALUES (11), (13), (15)"),
            format!("INSERT INTO {table_b} VALUES (22), (33)"),
        ] {
            let setup = first_wire
                .cycle(&[frame(b'Q', format!("{sql}\0").as_bytes())])
                .await;
            assert_eq!(tags(&setup), b"CZ");
        }
        let (_pause, selected, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        first_wire.write(&[frame(b'Q', first.as_bytes())]).await;
        tokio::task::spawn_blocking(move || selected.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("first scan entered its SQL filter");
        let right = second_wire.cycle(&[frame(b'Q', second.as_bytes())]).await;
        resume.send(()).unwrap();
        let left = first_wire.read_until_ready().await;
        let constant = first_wire.cycle(&[frame(b'Q', b"SELECT 44\0")]).await;
        drop((first_wire, second_wire));
        fixture.stop().await;
        (left, right, constant)
    }));

    // Assert
    assert_eq!(text_rows(&left), [b"11"]);
    let mut right_rows = text_rows(&right);
    right_rows.sort_unstable();
    assert_eq!(right_rows, [b"22", b"33"]);
    assert_eq!(text_rows(&constant), [b"44"]);
    for (parent, scanned, returned) in [(FIRST, 3, 1), (SECOND, 2, 2)] {
        assert_scan_span(&exports, parent, "pgwire.simple_query", scanned, returned);
    }
    let diagnostic = format!("{exports:?}");
    assert!(!diagnostic.contains(table_a));
    assert!(!diagnostic.contains(table_b));
    assert!(!diagnostic.contains("pg_sleep"));
    assert_eq!(
        exports
            .iter()
            .filter(|span| trace_attribute(span, "cassie.query.source_rows").is_some())
            .count(),
        2
    );
}

/// Refs #1614.
#[test]
fn should_report_fitted_prepared_scan_work_given_a_bound_parameter() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let sql = "SELECT n FROM private_prepared_scan WHERE n::text = $1::text";
    let parameter = "882331";

    // Act
    let (exports, (messages, failure)) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let mut wire = fixture.connect().await;
        for sql in [
            "CREATE TABLE private_prepared_scan (n INT)",
            "INSERT INTO private_prepared_scan VALUES (882331), (882332)",
        ] {
            let setup = wire
                .cycle(&[frame(b'Q', format!("{sql}\0").as_bytes())])
                .await;
            assert_eq!(tags(&setup), b"CZ");
        }
        wire.prepare("scan", sql).await;
        let messages = wire
            .cycle(&[
                FIRST.marker(),
                bind("", "scan", Some(parameter)),
                execute("", 0),
                sync(),
            ])
            .await;
        wire.prepare(
            "failure",
            "SELECT 1 / (n - 882331) FROM private_prepared_scan",
        )
        .await;
        let failure = wire
            .cycle(&[
                SECOND.marker(),
                bind("", "failure", None),
                execute("", 0),
                sync(),
            ])
            .await;
        drop(wire);
        fixture.stop().await;
        (messages, failure)
    }));

    // Assert
    assert_eq!(tags(&messages), b"12DCZ");
    assert_eq!(text_rows(&messages), [parameter.as_bytes()]);
    assert_scan_span(&exports, FIRST, "pgwire.execute", 2, 1);
    assert_eq!(tags(&failure), b"12EZ");
    let failed = exports
        .iter()
        .find(|span| span.name == "pgwire.execute" && span.trace_id == SECOND.trace.to_be_bytes())
        .expect("failed Execute");
    assert_eq!(failed.parent_span_id, SECOND.span.to_be_bytes());
    assert_statement_attributes(failed, "SELECT", Some("22012"));
    let diagnostic = format!("{exports:?}");
    for private in ["private_prepared_scan", parameter, "882332", "$1"] {
        assert!(!diagnostic.contains(private));
    }
}

fn trace_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a AttributeValue> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|attribute| attribute.value.as_ref())
}

fn assert_scan_span(exports: &[Span], parent: Parent, name: &str, scanned: i64, returned: i64) {
    let span = exports
        .iter()
        .find(|span| span.trace_id == parent.trace.to_be_bytes() && span.name == name)
        .expect("joined statement span");
    assert_eq!(span.parent_span_id, parent.span.to_be_bytes());
    let mut keys = span
        .attributes
        .iter()
        .map(|attribute| attribute.key.as_str())
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "cassie.query.memory_budget_bytes",
            "cassie.query.memory_peak_bytes",
            "cassie.query.source_path",
            "cassie.query.source_rows",
            "cassie.query.source_storage",
            "db.operation.name",
            "db.query.summary",
            "db.response.returned_rows",
            "db.system.name",
        ]
    );
    assert_eq!(
        trace_attribute(span, "cassie.query.source_path"),
        Some(&AttributeValue::StringValue("collection_scan".to_owned()))
    );
    assert_eq!(
        trace_attribute(span, "cassie.query.source_storage"),
        Some(&AttributeValue::StringValue("row".to_owned()))
    );
    for (key, value) in [
        ("cassie.query.source_rows", scanned),
        ("db.response.returned_rows", returned),
    ] {
        assert_eq!(
            trace_attribute(span, key),
            Some(&AttributeValue::IntValue(value))
        );
    }
    let Some(AttributeValue::IntValue(peak)) =
        trace_attribute(span, "cassie.query.memory_peak_bytes")
    else {
        panic!("query memory high water mark");
    };
    let Some(AttributeValue::IntValue(budget)) =
        trace_attribute(span, "cassie.query.memory_budget_bytes")
    else {
        panic!("query memory budget");
    };
    assert!((1..=*budget).contains(peak));
}

#[test]
fn should_trace_a_canceled_prepared_execute_without_a_terminal_write_child() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, (canceled, recovered)) = runtime.block_on(export_transport_traces(async {
        let fixture = Fixture::start().await;
        let (mut wire, backend_key) = fixture.connect_with_backend_key().await;
        wire.prepare("sleep", "SELECT pg_sleep($1::float8)").await;
        wire.write(&[FIRST.marker(), bind("active", "sleep", Some("30"))])
            .await;
        assert_eq!(wire.read().await.0, b'1');
        assert_eq!(wire.read().await.0, b'2');
        // Bind is complete before the hook is installed, and no Sync has retired the marker.
        let (_pause, selected, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        wire.write(&[execute("active", 0), sync()]).await;
        tokio::task::spawn_blocking(move || selected.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("marked Execute entered pg_sleep");
        fixture.cancel(backend_key).await;
        resume.send(()).unwrap();
        let canceled = wire.read_until_ready().await;
        let recovered = wire
            .cycle(&[
                bind("recovery", "sleep", Some("0")),
                execute("recovery", 0),
                sync(),
            ])
            .await;
        drop(wire);
        fixture.stop().await;
        (canceled, recovered)
    }));

    // Assert
    assert_eq!(tags(&canceled), b"EZ");
    assert!(canceled[0].1.windows(7).any(|field| field == b"C57014\0"));
    assert_eq!(canceled[1].1, b"I");
    assert_eq!(tags(&recovered), b"2DCZ");
    assert_eq!(text_rows(&recovered), [b"".as_slice()]);
    assert_canceled_execute_trace(&exports);
}

fn assert_canceled_execute_trace(exports: &[Span]) {
    let (responses, statements): (Vec<_>, Vec<_>) = exports
        .iter()
        .partition(|span| span.name == "pgwire.response.write");
    let [canceled, recovered] = statements.as_slice() else {
        panic!("expected two Execute statement spans");
    };
    assert_eq!(canceled.name, "pgwire.execute");
    assert_eq!(canceled.trace_id, FIRST.trace.to_be_bytes());
    assert_eq!(canceled.parent_span_id, FIRST.span.to_be_bytes());
    assert_eq!(
        canceled.status.as_ref().map(|status| status.code),
        Some(super::StatusCode::Error as i32)
    );
    assert!(canceled
        .status
        .as_ref()
        .is_some_and(|status| status.message.is_empty()));
    assert_statement_attributes(canceled, "SELECT", Some("57014"));
    assert_eq!(recovered.name, "pgwire.execute");
    assert_ne!(recovered.trace_id, canceled.trace_id);
    assert_eq!(recovered.parent_span_id.len(), 0);
    assert_statement_attributes(recovered, "SELECT", None);
    let [delivery] = responses.as_slice() else {
        panic!("only recovery should export a terminal write span");
    };
    assert_eq!(delivery.trace_id, recovered.trace_id);
    assert_eq!(delivery.parent_span_id, recovered.span_id);
    assert_eq!(delivery.attributes.len(), 0);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn operation_of(span: &Span) -> Option<&str> {
    text_attributes(span)
        .into_iter()
        .find_map(|(key, value)| (key == "db.operation.name").then_some(value))
}

fn assert_parents(exports: &[Span], expected: &[Option<Parent>]) {
    let spans = exports
        .iter()
        .filter(|span| span.name == "pgwire.execute")
        .collect::<Vec<_>>();
    assert_eq!(spans.len(), expected.len());
    for (span, expected) in spans.into_iter().zip(expected) {
        if let Some(expected) = expected {
            assert_eq!(span.trace_id, expected.trace.to_be_bytes());
            assert_eq!(span.parent_span_id, expected.span.to_be_bytes());
        } else {
            assert_eq!(span.parent_span_id.len(), 0);
            assert_ne!(span.trace_id, FIRST.trace.to_be_bytes());
            assert_ne!(span.trace_id, SECOND.trace.to_be_bytes());
            assert_ne!(span.trace_id, UNUSED.trace.to_be_bytes());
        }
        match operation_of(span) {
            Some(_) => assert_statement_attributes(span, "SELECT", None),
            // An empty statement has no operation to name.
            None => assert_eq!(text_attributes(span), [("db.system.name", "cassie")]),
        }
    }
    let diagnostic = format!("{exports:?}");
    assert!(!diagnostic.contains(INPUT));
    for parent in [FIRST, SECOND, UNUSED] {
        assert!(!diagnostic.contains(&parent.comment()));
    }
}

pub(super) struct Fixture {
    pub(super) cassie: Arc<Cassie>,
    pub(super) address: std::net::SocketAddr,
    pub(super) password: String,
    shutdown: Arc<Shutdown>,
    server: tokio::task::JoinHandle<Result<(), cassie::CassieError>>,
}

impl Fixture {
    pub(super) async fn start() -> Self {
        let config = CassieRuntimeConfig {
            password: uuid::Uuid::new_v4().to_string(),
            ..CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_in_memory_with_config(config.clone()).unwrap();
        Self::serve(cassie, config).await
    }

    pub(super) async fn start_local(directory: &std::path::Path) -> Self {
        let config = CassieRuntimeConfig {
            password: uuid::Uuid::new_v4().to_string(),
            ..CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_local_with_data_dir_and_config(directory, config.clone()).unwrap();
        Self::serve(cassie, config).await
    }

    pub(super) async fn serve(cassie: Cassie, config: CassieRuntimeConfig) -> Self {
        let password = config.password.clone();
        let cassie = Arc::new(cassie);
        cassie.startup().unwrap();
        let shutdown = Arc::new(Shutdown::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config,
            Arc::clone(&shutdown),
        ));
        Self {
            cassie,
            address,
            password,
            shutdown,
            server,
        }
    }

    pub(super) async fn connect(&self) -> Wire {
        self.connect_with_backend_key().await.0
    }

    async fn connect_with_backend_key(&self) -> (Wire, [u8; 8]) {
        let mut wire = Wire(BufStream::new(
            TcpStream::connect(self.address).await.unwrap(),
        ));
        let mut startup = 196_608_i32.to_be_bytes().to_vec();
        startup.extend_from_slice(b"user\0root\0database\0postgres\0\0");
        wire.write(&[frame_body(&startup)]).await;
        assert_eq!(wire.read().await, (b'R', 3_i32.to_be_bytes().to_vec()));
        let mut password = self.password.as_bytes().to_vec();
        password.push(0);
        let startup = wire.cycle(&[frame(b'p', &password)]).await;
        assert!(startup
            .iter()
            .any(|(tag, body)| *tag == b'S' && body == b"cassie_traceparent\x001\x00"));
        let key = startup
            .iter()
            .find(|(tag, _)| *tag == b'K')
            .expect("BackendKeyData")
            .1
            .as_slice()
            .try_into()
            .expect("3.0 backend key");
        (wire, key)
    }

    async fn cancel(&self, key: [u8; 8]) {
        let mut body = 80_877_102_i32.to_be_bytes().to_vec();
        body.extend_from_slice(&key);
        let count = tokio::time::timeout(Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(self.address).await.unwrap();
            socket.write_all(&frame_body(&body)).await.unwrap();
            socket.shutdown().await.unwrap();
            let mut reply = [0_u8; 1];
            socket.read(&mut reply).await.unwrap()
        })
        .await
        .expect("CancelRequest completed");
        assert_eq!(count, 0);
    }

    pub(super) async fn stop(self) {
        self.shutdown.request();
        self.server.await.unwrap().unwrap();
    }
}

type Message = (u8, Vec<u8>);

pub(super) struct Wire(BufStream<TcpStream>);

impl Wire {
    pub(super) async fn write(&mut self, messages: &[Vec<u8>]) {
        for message in messages {
            self.0.write_all(message).await.unwrap();
        }
        self.0.flush().await.unwrap();
    }

    pub(super) async fn read(&mut self) -> Message {
        tokio::time::timeout(Duration::from_secs(5), async {
            let tag = self.0.read_u8().await.unwrap();
            let size = self.0.read_u32().await.unwrap() - 4;
            let mut body = vec![0; usize::try_from(size).unwrap()];
            self.0.read_exact(&mut body).await.unwrap();
            (tag, body)
        })
        .await
        .expect("pgwire response frame")
    }

    pub(super) async fn cycle(&mut self, messages: &[Vec<u8>]) -> Vec<Message> {
        self.write(messages).await;
        self.read_until_ready().await
    }

    pub(super) async fn read_until_ready(&mut self) -> Vec<Message> {
        let mut frames = Vec::new();
        loop {
            let message = self.read().await;
            let ready = message.0 == b'Z';
            frames.push(message);
            if ready {
                return frames;
            }
        }
    }

    async fn prepare(&mut self, name: &str, sql: &str) {
        assert_eq!(tags(&self.cycle(&[parse(name, sql), sync()]).await), b"1Z");
    }

    async fn one_text(&mut self, marker: Vec<u8>) {
        let messages = self
            .cycle(&[
                marker,
                bind("", "statement", Some(INPUT)),
                execute("", 0),
                sync(),
            ])
            .await;
        assert_eq!(tags(&messages), b"12DCZ");
        assert_eq!(&messages[2].1[6..], INPUT.as_bytes());
    }

    async fn default_text(&mut self) {
        let messages = self
            .cycle(&[bind("", "statement", Some(INPUT)), execute("", 0), sync()])
            .await;
        assert_eq!(tags(&messages), b"2DCZ");
        assert_eq!(&messages[1].1[6..], INPUT.as_bytes());
    }
}

pub(super) fn tags(messages: &[Message]) -> Vec<u8> {
    messages.iter().map(|(tag, _)| *tag).collect()
}

fn text_rows(messages: &[Message]) -> Vec<&[u8]> {
    messages
        .iter()
        .filter(|(tag, _)| *tag == b'D')
        .map(|(_, body)| &body[6..])
        .collect()
}

fn frame_body(body: &[u8]) -> Vec<u8> {
    let mut encoded = u32::try_from(body.len() + 4)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    encoded.extend_from_slice(body);
    encoded
}

pub(super) fn frame(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut encoded = vec![tag];
    encoded.extend(frame_body(payload));
    encoded
}

pub(super) fn parse(name: &str, sql: &str) -> Vec<u8> {
    frame(b'P', format!("{name}\0{sql}\0\0\0").as_bytes())
}

pub(super) fn bind(portal: &str, statement: &str, parameter: Option<&str>) -> Vec<u8> {
    let mut payload = format!("{portal}\0{statement}\0").into_bytes();
    payload.extend_from_slice(&0_i16.to_be_bytes());
    if let Some(parameter) = parameter {
        payload.extend_from_slice(&1_i16.to_be_bytes());
        payload.extend_from_slice(&i32::try_from(parameter.len()).unwrap().to_be_bytes());
        payload.extend_from_slice(parameter.as_bytes());
    } else {
        payload.extend_from_slice(&0_i16.to_be_bytes());
    }
    payload.extend_from_slice(&0_i16.to_be_bytes());
    frame(b'B', &payload)
}

pub(super) fn execute(portal: &str, max_rows: i32) -> Vec<u8> {
    let mut payload = format!("{portal}\0").into_bytes();
    payload.extend_from_slice(&max_rows.to_be_bytes());
    frame(b'E', &payload)
}

pub(super) fn sync() -> Vec<u8> {
    frame(b'S', &[])
}
