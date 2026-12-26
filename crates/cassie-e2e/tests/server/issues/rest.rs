//! Open issues of the REST interface: each test shows the right answers.

use cassie::app::{Cassie, ProjectionReplayBatch, ProjectionReplayEvent};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

/// A REST server with the login session of one client.
struct Rest {
    runtime: tokio::runtime::Runtime,
    base_url: String,
    client: reqwest::Client,
    cookie: String,
    /// The database of the login session.
    database: String,
}

impl Rest {
    fn with(cassie: Cassie, setup: &[&str]) -> Self {
        cassie.startup().expect("server startup");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("REST runtime");
        let client = reqwest::Client::new();
        let database = cassie.default_database().to_owned();
        let (base_url, cookie) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let address = listener.local_addr().expect("listener address");
            tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
                listener,
                cassie,
                std::sync::Arc::new(cassie::shutdown::Shutdown::new()),
            ));
            let base_url = format!("http://{address}");
            let login = client
                .post(format!("{base_url}/api/v1/auth/login"))
                .json(&json!({
                    "username": "root",
                    "password": crate::support_sql::test_root_password(),
                }))
                .send()
                .await
                .expect("login");
            let cookie = login.headers()["set-cookie"].to_str().expect("cookie");
            let cookie = cookie.split(';').next().expect("session cookie").to_owned();
            (base_url, cookie)
        });
        let rest = Self {
            runtime,
            base_url,
            client,
            cookie,
            database,
        };
        for statement in setup {
            let (status, body) = rest.execute(statement);
            assert_eq!(status, StatusCode::OK, "setup failed: {statement}: {body}");
        }
        rest
    }

    fn start(setup: &[&str]) -> Self {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
        Self::with(cassie, setup)
    }

    fn request(&self, method: Method, path: &str, body: Option<&Value>) -> (StatusCode, Value) {
        self.runtime.block_on(async {
            let mut request = self
                .client
                .request(method, format!("{}{path}", self.base_url))
                .header("cookie", &self.cookie);
            if let Some(body) = body {
                request = request.json(body);
            }
            let response = request.send().await.expect("response");
            let status = response.status();
            let text = response.text().await.expect("response body");
            let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
            (status, body)
        })
    }

    fn execute(&self, sql: &str) -> (StatusCode, Value) {
        let body = json!({"database": self.database, "sql": sql});
        self.request(Method::POST, "/api/v1/admin/query/execute", Some(&body))
    }

    fn accepts(&self, sql: &str) -> bool {
        self.execute(sql).0 == StatusCode::OK
    }

    /// The first value of each row.
    fn column(&self, sql: &str) -> Vec<Value> {
        let (status, body) = self.execute(sql);
        assert_eq!(status, StatusCode::OK, "{sql}: {body}");
        body["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|row| row[0].clone())
            .collect()
    }
}

/// Refs #2537.
#[test]
fn should_undo_a_rolled_back_change_or_refuse_begin() {
    // Arrange
    let rest = Rest::start(&[
        "CREATE TABLE tx (id INT PRIMARY KEY, v TEXT)",
        "INSERT INTO tx VALUES (1, 'before')",
    ]);

    // Act
    let begin = rest.accepts("BEGIN");
    rest.accepts("UPDATE tx SET v = 'changed' WHERE id = 1");
    rest.accepts("ROLLBACK");
    let stored = rest.column("SELECT v FROM tx WHERE id = 1");

    // Assert
    assert!(
        !begin || stored == ["before"],
        "BEGIN was accepted, but ROLLBACK left {stored:?}"
    );
}

/// Refs #2537.
#[test]
fn should_keep_a_setting_for_the_login_session_or_refuse_it() {
    // Arrange
    let rest = Rest::start(&["CREATE SCHEMA app"]);

    // Act
    let set = rest.accepts("SET search_path = app");
    let shown = rest.column("SHOW search_path");

    // Assert
    assert!(
        !set || shown == ["app"],
        "SET was accepted, but SHOW gives {shown:?}"
    );
}

/// Refs #2537.
#[test]
fn should_keep_a_prepared_statement_for_the_login_session_or_refuse_it() {
    // Arrange
    let rest = Rest::start(&[]);

    // Act
    let prepared = rest.accepts("PREPARE p AS SELECT 1");
    let executed = rest.execute("EXECUTE p");

    // Assert
    assert!(
        !prepared || executed.0 == StatusCode::OK,
        "PREPARE was accepted, but EXECUTE gives {executed:?}"
    );
}

/// Refs #2539.
#[test]
fn should_return_a_computed_json_value_in_the_form_of_a_stored_one() {
    // Arrange
    let rest = Rest::start(&[
        "CREATE TABLE js (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO js VALUES (1, '{"n": 2.50}')"#,
    ]);
    let stored = rest.column("SELECT j FROM js");

    // Act
    let computed = rest.column("SELECT j || '{}'::jsonb FROM js");

    // Assert
    assert_eq!(computed, stored);
}

/// Refs #2539.
#[test]
fn should_return_every_json_value_of_a_column_in_one_form() {
    // Arrange
    let rest = Rest::start(&[
        "CREATE TABLE js (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO js VALUES (1, '{"n": 2.50}')"#,
    ]);

    // Act
    let values = rest.column("SELECT j FROM js UNION ALL SELECT '{}'::jsonb");

    // Assert
    let nested = values.iter().filter(|value| value.is_object()).count();
    assert!(
        nested == 0 || nested == 2,
        "both forms in one column: {values:?}"
    );
}

/// Refs #2539.
#[test]
fn should_refuse_a_number_in_an_array_that_json_cannot_hold() {
    // Arrange
    let rest = Rest::start(&[]);
    let statements = [
        "SELECT 'NaN'::float8",
        "SELECT 'NaN'::real",
        "SELECT '-Infinity'::real",
        "SELECT ARRAY['NaN'::float8, 1]",
        "SELECT ARRAY['Infinity'::float8, 1]",
        "SELECT ARRAY['Infinity'::real, 1]",
    ];

    // Act
    let accepted = statements
        .into_iter()
        .filter(|statement| rest.accepts(statement))
        .collect::<Vec<_>>();

    // Assert
    assert!(accepted.is_empty(), "accepted: {accepted:#?}");
}

/// Refs #2544.
#[test]
fn should_decode_the_database_name_in_the_address_of_a_catalog() {
    // Arrange
    let rest = Rest::start(&[r#"CREATE DATABASE "dé""#, r#"CREATE DATABASE "Up-1""#]);

    // Act
    let answers = ["d%C3%A9", "Up%2D1"].map(|name| {
        let path = format!("/api/v1/admin/catalog?database={name}");
        rest.request(Method::GET, &path, None).0
    });

    // Assert
    assert_eq!(answers, [StatusCode::OK, StatusCode::OK]);
}

/// Refs #2544.
#[test]
fn should_decode_the_document_id_in_an_address() {
    // Arrange
    let rest = rest_with_documents();

    // Act
    let answers = ["plain", "note%20%C3%A9"].map(|id| {
        let path = format!("/api/v1/collections/notes/documents/{id}");
        rest.request(Method::GET, &path, None)
    });

    // Assert
    let statuses = answers.each_ref().map(|(status, _)| *status);
    assert_eq!(statuses, [StatusCode::OK, StatusCode::OK], "{answers:?}");
}

fn rest_with_documents() -> Rest {
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    let rest = Rest::with(cassie.clone(), &["CREATE TABLE notes (title TEXT)"]);
    let events = ["plain", "note é"]
        .into_iter()
        .enumerate()
        .map(|(number, document_id)| ProjectionReplayEvent {
            event_id: format!("event-{number}"),
            checkpoint: format!("checkpoint-{number}"),
            position: None,
            document_id: document_id.to_owned(),
            payload: Some(json!({"title": "first"})),
        })
        .collect();
    let batch = ProjectionReplayBatch {
        projection: crate::support_sql::canonical_test_collection(&cassie, "notes"),
        source_identity: "notes-stream".to_owned(),
        batch_id: "notes-1".to_owned(),
        lag: 0,
        events,
    };
    cassie
        .replay_projection_batch(batch)
        .expect("replay documents with chosen ids");
    rest
}

/// Refs #2544.
#[test]
fn should_delete_the_document_identified_by_an_encoded_path_segment() {
    // Arrange
    let rest = rest_with_documents();
    let path = "/api/v1/collections/notes/documents/note%20%C3%A9";

    // Act
    let deleted = rest.request(Method::DELETE, path, None);
    let remaining = rest.request(Method::GET, path, None);

    // Assert
    assert_eq!(deleted, (StatusCode::OK, json!({"deleted": true})));
    assert_eq!(remaining.0, StatusCode::NOT_FOUND);
}

/// Refs #2544.
#[test]
fn should_return_the_sqlstate_of_a_failed_statement() {
    // Arrange
    let rest = Rest::start(&[
        "CREATE TABLE limited (id INT PRIMARY KEY, v INT CHECK (v > 0))",
        "INSERT INTO limited VALUES (1, 1)",
    ]);
    let statements = [
        ("INSERT INTO limited VALUES (1, 2)", "23505"),
        ("INSERT INTO limited VALUES (2, 0)", "23514"),
    ];

    // Act
    let answers = statements.map(|(statement, sqlstate)| {
        let (_, body) = rest.execute(statement);
        (
            body["sqlstate"] == sqlstate && body["error"].is_string(),
            body,
        )
    });

    // Assert
    assert!(answers.iter().all(|(found, _)| *found), "{answers:#?}");
}

/// Refs #2539.
#[test]
fn should_return_a_number_taken_out_of_a_json_value_as_a_number() {
    // Arrange
    let rest = Rest::start(&[
        "CREATE TABLE js (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO js VALUES (1, '{"n": 2.50}')"#,
    ]);

    // Act
    let values = rest.column("SELECT j->'n' FROM js");

    // Assert
    assert!(values[0].is_number(), "{values:?}");
}
