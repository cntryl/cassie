use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use diesel::deserialize::{self, QueryableByName};
use diesel::pg::Pg;
use diesel::prelude::*;
use diesel::result::{DatabaseErrorKind, Error};
use diesel::row::NamedRow;
use diesel::sql_types::{BigInt, Integer, Text};

struct CompatibilityServer {
    addr: SocketAddr,
    server: tokio::task::JoinHandle<()>,
}

impl CompatibilityServer {
    async fn start() -> Self {
        let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
        crate::support_sql::test_root_password().clone_into(&mut config.password);
        let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("construct Cassie");
        cassie.startup().expect("start Cassie");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let _ =
                cassie::pgwire::server::run_with_listener(listener, Arc::new(cassie), config).await;
        });
        Self { addr, server }
    }

    async fn shutdown(self) {
        self.server.abort();
        let _ = self.server.await;
    }
}

struct TextRow {
    value: String,
}

struct CountRow {
    value: i64,
}

struct IntegerRow {
    value: i32,
}

struct JoinedRow {
    title: String,
    status: String,
}

impl QueryableByName<Pg> for TextRow {
    fn build<'a>(row: &impl NamedRow<'a, Pg>) -> deserialize::Result<Self> {
        Ok(Self {
            value: NamedRow::get::<Text, String>(row, "value")?,
        })
    }
}

impl QueryableByName<Pg> for CountRow {
    fn build<'a>(row: &impl NamedRow<'a, Pg>) -> deserialize::Result<Self> {
        Ok(Self {
            value: NamedRow::get::<BigInt, i64>(row, "value")?,
        })
    }
}

impl QueryableByName<Pg> for IntegerRow {
    fn build<'a>(row: &impl NamedRow<'a, Pg>) -> deserialize::Result<Self> {
        Ok(Self {
            value: NamedRow::get::<Integer, i32>(row, "value")?,
        })
    }
}

impl QueryableByName<Pg> for JoinedRow {
    fn build<'a>(row: &impl NamedRow<'a, Pg>) -> deserialize::Result<Self> {
        Ok(Self {
            title: NamedRow::get::<Text, String>(row, "title")?,
            status: NamedRow::get::<Text, String>(row, "status")?,
        })
    }
}

fn text_value(connection: &mut PgConnection, sql: &str, bind: &[&str]) -> Result<String, Error> {
    let query = diesel::sql_query(sql);
    let row = match bind {
        [] => query.get_result::<TextRow>(connection)?,
        [first] => query
            .bind::<Text, _>((*first).to_owned())
            .get_result::<TextRow>(connection)?,
        [first, second] => query
            .bind::<Text, _>((*first).to_owned())
            .bind::<Text, _>((*second).to_owned())
            .get_result::<TextRow>(connection)?,
        _ => unreachable!("text_value supports at most two binds"),
    };
    Ok(row.value)
}

fn title_for_first_row(connection: &mut PgConnection, table: &str) -> Result<String, Error> {
    Ok(
        diesel::sql_query(format!("SELECT title AS value FROM {table} WHERE id = $1"))
            .bind::<Integer, _>(1_i32)
            .get_result::<TextRow>(connection)?
            .value,
    )
}

fn create_probe_data(connection: &mut PgConnection) -> Result<(), Error> {
    diesel::sql_query(
        "CREATE TABLE compat_diesel_probe (id INT PRIMARY KEY, title TEXT NOT NULL UNIQUE)",
    )
    .execute(connection)?;
    diesel::sql_query(
        "CREATE TABLE compat_diesel_status (id INT PRIMARY KEY, status TEXT NOT NULL)",
    )
    .execute(connection)?;

    connection.transaction::<_, Error, _>(|connection| {
        diesel::sql_query("INSERT INTO compat_diesel_probe (id, title) VALUES ($1, $2)")
            .bind::<Integer, _>(1_i32)
            .bind::<Text, _>("alpha")
            .execute(connection)?;
        diesel::sql_query("INSERT INTO compat_diesel_status (id, status) VALUES ($1, $2)")
            .bind::<Integer, _>(1_i32)
            .bind::<Text, _>("active")
            .execute(connection)?;
        Ok(())
    })
}

fn backend_pid(connection: &mut PgConnection) -> Result<i32, Error> {
    Ok(diesel::sql_query("SELECT pg_backend_pid() AS value")
        .get_result::<IntegerRow>(connection)?
        .value)
}

fn assert_unique_violation(error: &Error) {
    let Error::DatabaseError(actual, _) = error else {
        panic!("expected database error, got {error}");
    };
    assert!(matches!(actual, DatabaseErrorKind::UniqueViolation));
}

fn database_error_message(error: &Error) -> &str {
    let Error::DatabaseError(_, information) = error else {
        panic!("expected database error, got {error}");
    };
    information.message()
}

fn qualify_named_schema(
    connection: &mut PgConnection,
    original_pid: i32,
) -> Result<Vec<String>, Error> {
    for sql in [
        "CREATE SCHEMA compat_diesel_namespace",
        "CREATE TABLE public.compat_diesel_shadow (id INT PRIMARY KEY, title TEXT NOT NULL)",
        "CREATE TABLE compat_diesel_namespace.compat_diesel_shadow \
         (id INT PRIMARY KEY, title TEXT NOT NULL)",
    ] {
        diesel::sql_query(sql).execute(connection)?;
    }
    for (sql, title) in [
        (
            "INSERT INTO public.compat_diesel_shadow VALUES ($1, $2)",
            "public",
        ),
        (
            "INSERT INTO compat_diesel_namespace.compat_diesel_shadow VALUES ($1, $2)",
            "named",
        ),
    ] {
        diesel::sql_query(sql)
            .bind::<Integer, _>(1_i32)
            .bind::<Text, _>(title)
            .execute(connection)?;
    }
    diesel::sql_query("SET search_path = compat_diesel_namespace, public").execute(connection)?;
    let named_schema = text_value(connection, "SELECT current_schema() AS value", &[])?;
    let named_discovery = text_value(
        connection,
        "SELECT table_schema AS value FROM information_schema.tables \
         WHERE table_schema = $1 AND table_name = $2",
        &["compat_diesel_namespace", "compat_diesel_shadow"],
    )?;
    let named_shadow = title_for_first_row(connection, "compat_diesel_shadow")?;
    diesel::sql_query("SET search_path = public").execute(connection)?;
    let restored_schema = text_value(connection, "SELECT current_schema() AS value", &[])?;
    let public_shadow = title_for_first_row(connection, "compat_diesel_shadow")?;
    assert_eq!(
        backend_pid(connection)?,
        original_pid,
        "schema workflow changed session"
    );
    Ok(vec![
        format!("diesel_named_schema={named_schema}"),
        format!("diesel_named_discovery={named_discovery}"),
        format!("diesel_named_shadow={named_shadow}"),
        format!("diesel_public_shadow={public_shadow}"),
        format!("diesel_restored_schema={restored_schema}"),
        "diesel_schema_same_session=true".to_owned(),
    ])
}

fn run_diesel_probe(url: &str) -> Result<Vec<String>, Error> {
    let connection = &mut PgConnection::establish(url)
        .unwrap_or_else(|error| panic!("establish Diesel connection: {error}"));
    create_probe_data(connection)?;

    let catalog = text_value(
        connection,
        "SELECT table_name AS value FROM information_schema.tables WHERE table_name = $1",
        &["compat_diesel_probe"],
    )?;
    let prepared = title_for_first_row(connection, "compat_diesel_probe")?;
    let joined = diesel::sql_query(
        "SELECT p.title AS title, s.status AS status \
         FROM compat_diesel_probe p JOIN compat_diesel_status s ON p.id = s.id \
         WHERE p.id = $1",
    )
    .bind::<Integer, _>(1_i32)
    .get_result::<JoinedRow>(connection)?;

    let rollback = connection.transaction::<(), Error, _>(|connection| {
        diesel::sql_query("INSERT INTO compat_diesel_probe (id, title) VALUES ($1, $2)")
            .bind::<Integer, _>(2_i32)
            .bind::<Text, _>("beta")
            .execute(connection)?;
        Err(Error::RollbackTransaction)
    });
    assert!(matches!(rollback, Err(Error::RollbackTransaction)));
    let row_count = diesel::sql_query("SELECT COUNT(*) AS value FROM compat_diesel_probe")
        .get_result::<CountRow>(connection)?
        .value;
    let original_pid = backend_pid(connection)?;
    assert_ne!(
        original_pid, 0,
        "backend PID must identify an active session"
    );

    let duplicate =
        diesel::sql_query("INSERT INTO compat_diesel_probe (id, title) VALUES ($1, $2)")
            .bind::<Integer, _>(3_i32)
            .bind::<Text, _>("alpha")
            .execute(connection)
            .expect_err("duplicate unique value should fail");
    assert_unique_violation(&duplicate);
    let after_duplicate = title_for_first_row(connection, "compat_diesel_probe")?;
    assert_eq!(
        backend_pid(connection)?,
        original_pid,
        "session after duplicate"
    );

    let missing = diesel::sql_query("SELECT title FROM compat_diesel_missing")
        .execute(connection)
        .expect_err("missing relation should fail");
    let missing_message = database_error_message(&missing);
    assert!(
        missing_message.contains("does not exist"),
        "unexpected missing relation error: {missing_message}"
    );
    let after_missing = title_for_first_row(connection, "compat_diesel_probe")?;
    assert_eq!(
        backend_pid(connection)?,
        original_pid,
        "session after missing relation"
    );
    let schema_markers = qualify_named_schema(connection, original_pid)?;

    let mut markers = vec![
        format!("diesel_catalog={catalog}"),
        format!("diesel_prepared={prepared}"),
        format!("diesel_transaction_row_count={row_count}"),
        format!("diesel_join={}:{}", joined.title, joined.status),
        "diesel_duplicate_error=unique_violation".to_owned(),
        format!("diesel_after_duplicate={after_duplicate}"),
        "diesel_missing_error=relation_missing".to_owned(),
        format!("diesel_after_missing={after_missing}"),
        "diesel_same_session=true".to_owned(),
    ];
    markers.extend(schema_markers);
    Ok(markers)
}

#[test]
fn should_validate_diesel_read_model_probe() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let server = CompatibilityServer::start().await;
        let url = format!(
            "postgresql://root:{}@127.0.0.1:{}/postgres",
            crate::support_sql::test_root_password(),
            server.addr.port()
        );

        // Act
        let result = tokio::time::timeout(
            Duration::from_secs(60),
            tokio::task::spawn_blocking(move || run_diesel_probe(&url)),
        )
        .await;
        server.shutdown().await;

        // Assert
        let observed = result
            .expect("Diesel probe should finish before the hang guard")
            .expect("Diesel probe task should complete")
            .unwrap_or_else(|error| panic!("Diesel probe failed: {error}"));
        let expected = [
            "diesel_catalog=compat_diesel_probe",
            "diesel_prepared=alpha",
            "diesel_transaction_row_count=1",
            "diesel_join=alpha:active",
            "diesel_duplicate_error=unique_violation",
            "diesel_after_duplicate=alpha",
            "diesel_missing_error=relation_missing",
            "diesel_after_missing=alpha",
            "diesel_same_session=true",
            "diesel_named_schema=compat_diesel_namespace",
            "diesel_named_discovery=compat_diesel_namespace",
            "diesel_named_shadow=named",
            "diesel_public_shadow=public",
            "diesel_restored_schema=public",
            "diesel_schema_same_session=true",
        ];
        assert_eq!(observed, expected);
    });
}
