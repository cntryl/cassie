//! How a write asks the embedding provider for the vectors of its rows.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig};
use cassie::embeddings::{Embedding, EmbeddingError, EmbeddingProvider};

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
            .map(|_| Embedding {
                values: vec![1.0, 0.0, 0.0],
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
