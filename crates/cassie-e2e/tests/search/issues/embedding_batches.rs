//! How a write asks the embedding provider for the vectors of its rows.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig};
use cassie::embeddings::{Embedding, EmbeddingError, EmbeddingProvider};
use cassie::sql::ast::{CopyFormat, CopyStatement};

/// Ends a wait that a right answer never needs.
const HANG_GUARD: Duration = Duration::from_secs(20);

/// Records the size of each request. A request with the text `slow` is held
/// until the test releases it.
struct Provider {
    requests: Mutex<Vec<usize>>,
    entered: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

impl EmbeddingProvider for Provider {
    fn provider_name(&self) -> &'static str {
        "local"
    }
    fn model_name(&self) -> &'static str {
        "deterministic-test"
    }
    fn dimensions(&self) -> usize {
        3
    }
    fn embed_documents(&self, inputs: &[String]) -> Result<Vec<Embedding>, EmbeddingError> {
        self.requests.lock().expect("requests").push(inputs.len());
        if inputs.iter().any(|input| input == "refused") {
            return Err(EmbeddingError::Unavailable {
                provider: "local".to_string(),
                reason: "the test refuses this text".to_string(),
            });
        }
        if inputs.iter().any(|input| input == "slow") {
            let _ = self.entered.lock().expect("entered").send(());
            let _ = self
                .release
                .lock()
                .expect("release")
                .recv_timeout(HANG_GUARD * 3);
        }
        Ok(inputs
            .iter()
            .map(|input| Embedding {
                values: vec![1.0, f32::from(input.as_bytes()[0]), 0.0],
            })
            .collect())
    }
}

fn run(cassie: &Cassie, sql: &str) {
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The rows of a query as text, one line for each row.
fn rows(cassie: &Cassie, sql: &str) -> Vec<String> {
    let session = cassie.create_session("tester", None);
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    result
        .rows()
        .iter()
        .map(|row| {
            let cells = row.iter().map(|value| match value {
                cassie::types::Value::String(text) => text.clone(),
                other => format!("{other:?}"),
            });
            cells.collect::<Vec<_>>().join("|")
        })
        .collect()
}

/// A server whose table `t` embeds `body`, with the channels of its provider.
fn embedding_table() -> (Cassie, Arc<Provider>, Receiver<()>, Sender<()>) {
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.embeddings = EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
        model: "deterministic-test".to_string(),
        dimensions: 3,
    });
    let mut cassie = Cassie::new_in_memory_with_config(config).expect("in-memory server");
    cassie.startup().expect("server startup");
    crate::support_sql::install_vector_extension(&cassie);
    let (entered, was_entered) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let provider = Arc::new(Provider {
        requests: Mutex::new(Vec::new()),
        entered: Mutex::new(entered),
        release: Mutex::new(released),
    });
    cassie.embedding_provider = provider.clone();
    run(
        &cassie,
        "CREATE TABLE t (id TEXT, body TEXT, embedding VECTOR(3))",
    );
    run(
        &cassie,
        "CREATE INDEX t_e ON t USING vector (embedding) WITH (source_field = body)",
    );
    (cassie, provider, was_entered, release)
}

/// Refs #2045.
#[test]
fn should_request_the_embeddings_of_one_statement_in_one_batch() {
    // Arrange
    let (cassie, provider, _was_entered, _release) = embedding_table();
    let requests = || std::mem::take(&mut *provider.requests.lock().expect("requests"));
    let _ = requests();

    // Act
    run(
        &cassie,
        "INSERT INTO t (id, body) VALUES ('1', 'a'), ('2', 'b'), ('3', 'c')",
    );
    let inserted = requests();
    run(&cassie, "UPDATE t SET body = 'd'");
    let updated = requests();

    // Assert
    assert_eq!((inserted, updated), (vec![3], vec![3]));
}

/// Refs #2045.
#[test]
fn should_let_another_session_write_while_an_embedding_is_requested() {
    // Arrange
    let (cassie, _provider, was_entered, release) = embedding_table();
    let slow_writer = cassie.clone();
    let slow = std::thread::spawn(move || {
        run(
            &slow_writer,
            "INSERT INTO t (id, body) VALUES ('1', 'slow')",
        );
    });
    was_entered
        .recv_timeout(HANG_GUARD)
        .expect("the provider was asked");
    let (done, was_done) = mpsc::channel();

    // Act
    let other_writer = cassie.clone();
    let other = std::thread::spawn(move || {
        run(
            &other_writer,
            "INSERT INTO t (id, embedding) VALUES ('2', '[0,0,1]')",
        );
        let _ = done.send(());
    });
    let finished_while_pending = was_done.recv_timeout(HANG_GUARD).is_ok();
    let _ = release.send(());
    let outcomes = [slow.join().is_ok(), other.join().is_ok()];

    // Assert
    assert_eq!(outcomes, [true, true]);
    assert!(
        finished_while_pending,
        "the write waited for the embedding request of another session"
    );
}

/// Runs `sql` while its request for the text `slow` is held, runs `meanwhile`
/// in another session, and then lets the provider answer.
fn run_during_a_request(
    (cassie, was_entered, release): (&Cassie, &Receiver<()>, &Sender<()>),
    sql: &'static str,
    meanwhile: &str,
) {
    let writer = cassie.clone();
    let slow = std::thread::spawn(move || run(&writer, sql));
    was_entered
        .recv_timeout(HANG_GUARD)
        .expect("the provider was asked");
    run(cassie, meanwhile);
    let _ = release.send(());
    slow.join().expect("the held statement");
}

/// Refs #2045.
#[test]
fn should_embed_the_text_that_a_row_has_after_the_request() {
    // Arrange
    let (cassie, _provider, was_entered, release) = embedding_table();
    run(&cassie, "CREATE TABLE source (id TEXT, body TEXT)");
    run(&cassie, "INSERT INTO source VALUES ('1', 'slow')");

    // Act
    run_during_a_request(
        (&cassie, &was_entered, &release),
        "INSERT INTO t (id, body) SELECT id, body FROM source",
        "UPDATE source SET body = 'a'",
    );

    // Assert
    assert_eq!(
        rows(
            &cassie,
            "SELECT body, embedding = '[1,97,0]'::vector FROM t"
        ),
        ["a|Bool(true)"]
    );
}

/// Refs #2045.
#[test]
fn should_publish_nothing_when_the_provider_fails() {
    // Arrange
    let (cassie, _provider, _was_entered, _release) = embedding_table();
    run(&cassie, "INSERT INTO t (id, body) VALUES ('1', 'a')");
    let session = cassie.create_session("tester", None);

    // Act
    let failed = [
        "INSERT INTO t (id, body) VALUES ('2', 'b'), ('3', 'refused')",
        "UPDATE t SET body = 'refused'",
    ]
    .map(|sql| cassie.execute_sql(&session, sql, vec![]).is_err());

    // Assert
    assert_eq!(failed, [true, true]);
    assert_eq!(rows(&cassie, "SELECT id, body FROM t"), ["1|a"]);
}

/// Refs #2045.
#[test]
fn should_stop_an_embedding_request_when_the_statement_is_canceled() {
    // Arrange
    let (cassie, _provider, was_entered, release) = embedding_table();
    let session = cassie.create_session("tester", None);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let (writer, handle) = (cassie.clone(), cancellation.clone());
    let slow = std::thread::spawn(move || {
        writer
            .execute_sql_with_cancellation(
                &session,
                "INSERT INTO t (id, body) VALUES ('1', 'slow')",
                vec![],
                &handle,
            )
            .is_err()
    });
    was_entered
        .recv_timeout(HANG_GUARD)
        .expect("the provider was asked");

    // Act
    cancellation.cancel();
    let _ = release.send(());
    let failed = slow.join().expect("the canceled statement");

    // Assert
    assert!(failed, "the canceled statement succeeded");
    assert_eq!(rows(&cassie, "SELECT id FROM t"), Vec::<String>::new());
}

/// Refs #2045.
#[test]
fn should_leave_no_gap_in_a_sequence_when_embeddings_are_requested() {
    // Arrange
    let (cassie, provider, _was_entered, _release) = embedding_table();
    run(
        &cassie,
        "CREATE TABLE s (id SERIAL, twin INT, body TEXT, embedding VECTOR(3))",
    );
    run(&cassie, "CREATE SEQUENCE twins");
    run(
        &cassie,
        "CREATE INDEX s_e ON s USING vector (embedding) WITH (source_field = body)",
    );
    provider.requests.lock().expect("requests").clear();

    // Act
    for _ in 0..2 {
        run(
            &cassie,
            "INSERT INTO s (twin, body) VALUES (nextval('twins'), 'a'), (nextval('twins'), 'b')",
        );
    }

    // Assert
    assert_eq!(
        rows(
            &cassie,
            "SELECT id::text, twin::text, body FROM s ORDER BY id"
        ),
        ["1|1|a", "2|2|b", "3|3|a", "4|4|b"]
    );
    assert_eq!(*provider.requests.lock().expect("requests"), [2, 2]);
}

/// Refs #2045.
#[test]
fn should_batch_the_embeddings_of_every_kind_of_write() {
    // Arrange
    let (cassie, provider, _was_entered, _release) = embedding_table();
    run(&cassie, "CREATE UNIQUE INDEX t_id ON t (id)");
    run(&cassie, "CREATE TABLE source (id TEXT, body TEXT)");
    run(&cassie, "INSERT INTO source VALUES ('2', 'm'), ('5', 'n')");
    let requests = || std::mem::take(&mut *provider.requests.lock().expect("requests"));
    let session = cassie.create_session("tester", None);
    let step = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        requests()
    };

    // Act
    let inserted = step("INSERT INTO t (id, body) VALUES ('1', 'a'), ('2', 'b')");
    let upserted = step(
        "INSERT INTO t (id, body) VALUES ('1', 'x'), ('3', 'c') \
         ON CONFLICT (id) DO UPDATE SET body = excluded.body",
    );
    let merged = step(
        "MERGE INTO t USING source ON t.id = source.id \
         WHEN MATCHED THEN UPDATE SET body = source.body \
         WHEN NOT MATCHED THEN INSERT (id, body) VALUES (source.id, source.body)",
    );
    step("BEGIN");
    let staged = step("UPDATE t SET body = 'z' WHERE id IN ('1', '3')");
    step("COMMIT");
    let returned = rows(
        &cassie,
        "INSERT INTO t (id, body) VALUES ('6', 'f') RETURNING (embedding = '[1,102,0]'::vector)::text",
    );

    // Assert
    assert_eq!(
        (inserted, merged, staged),
        (vec![2], vec![2], vec![2]),
        "requests of INSERT, MERGE and UPDATE in a transaction"
    );
    assert!(upserted.len() <= 2, "requests of the upsert: {upserted:?}");
    assert_eq!(returned, ["true"]);
    assert_eq!(
        rows(
            &cassie,
            "SELECT id, body, (embedding <-> ('[1,' || ascii(body) || ',0]')::vector)::text \
             FROM t ORDER BY id"
        ),
        ["1|z|0", "2|m|0", "3|z|0", "5|n|0", "6|f|0"]
    );
}

/// Refs #2045.
#[test]
fn should_batch_the_embeddings_of_rows_that_predate_their_index() {
    // Arrange
    let (cassie, provider, _was_entered, _release) = embedding_table();
    run(
        &cassie,
        "CREATE TABLE late (id TEXT, body TEXT, embedding VECTOR(3))",
    );
    run(
        &cassie,
        "INSERT INTO late (id, body) VALUES ('1', 'a'), ('2', 'b'), ('3', 'c')",
    );
    provider.requests.lock().expect("requests").clear();

    // Act
    run(
        &cassie,
        "CREATE INDEX late_e ON late USING vector (embedding) WITH (source_field = body)",
    );

    // Assert
    assert_eq!(*provider.requests.lock().expect("requests"), [3]);
    assert_eq!(
        rows(
            &cassie,
            "SELECT id FROM late ORDER BY embedding <-> '[1,98,0]' LIMIT 1"
        ),
        ["2"]
    );
}

/// Refs #2045.
#[test]
fn should_batch_the_embeddings_of_copied_rows() {
    // Arrange
    let (cassie, provider, _was_entered, _release) = embedding_table();
    run(
        &cassie,
        "CREATE TABLE c (id SERIAL, body TEXT, embedding VECTOR(3))",
    );
    run(
        &cassie,
        "CREATE INDEX c_e ON c USING vector (embedding) WITH (source_field = body)",
    );
    provider.requests.lock().expect("requests").clear();
    let statement = CopyStatement {
        table: "c".into(),
        columns: vec!["body".into()],
        format: CopyFormat::Csv,
        header: false,
    };
    let session = cassie.create_session("tester", None);

    // Act
    let copied = cassie.copy_from_csv_stdin(&session, &statement, b"a\nb\nc\n");

    // Assert
    assert_eq!(copied.expect("copy"), 3);
    assert_eq!(*provider.requests.lock().expect("requests"), [3]);
    assert_eq!(
        rows(
            &cassie,
            "SELECT id::text, (embedding <-> ('[1,' || ascii(body) || ',0]')::vector)::text \
             FROM c ORDER BY id"
        ),
        ["1|0", "2|0", "3|0"]
    );
}
