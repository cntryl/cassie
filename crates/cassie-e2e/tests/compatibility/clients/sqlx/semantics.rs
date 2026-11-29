use std::net::SocketAddr;
use std::sync::Arc;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use sqlx::postgres::PgPoolOptions;
use sqlx::Connection;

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

async fn backend_pid(connection: &mut sqlx::PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_backend_pid()::BIGINT")
        .fetch_one(connection)
        .await
}

async fn read_probe_title(connection: &mut sqlx::PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT title FROM compat_sqlx_probe WHERE id = $1")
        .bind(1_i32)
        .fetch_one(connection)
        .await
}

async fn prepare_named_schema(connection: &mut sqlx::PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query("CREATE SCHEMA compat_sqlx_named")
        .execute(&mut *connection)
        .await?;
    sqlx::query(
        "CREATE TABLE public.compat_sqlx_probe (id INT PRIMARY KEY, title TEXT NOT NULL UNIQUE)",
    )
    .execute(&mut *connection)
    .await?;
    sqlx::query("INSERT INTO public.compat_sqlx_probe (id, title) VALUES ($1, $2)")
        .bind(1_i32)
        .bind("public-shadow")
        .execute(&mut *connection)
        .await?;
    sqlx::query("SET search_path = compat_sqlx_named, public")
        .execute(&mut *connection)
        .await?;
    let current_schema: String = sqlx::query_scalar("SELECT current_schema()::TEXT")
        .fetch_one(&mut *connection)
        .await?;
    sqlx::query("CREATE TABLE compat_sqlx_probe (id INT PRIMARY KEY, title TEXT NOT NULL UNIQUE)")
        .execute(&mut *connection)
        .await?;
    Ok(current_schema)
}

async fn restore_public_schema(
    connection: &mut sqlx::PgConnection,
) -> Result<(String, String, i64), sqlx::Error> {
    sqlx::query("SET search_path = public")
        .execute(&mut *connection)
        .await?;
    let restored_schema: String = sqlx::query_scalar("SELECT current_schema()::TEXT")
        .fetch_one(&mut *connection)
        .await?;
    let public_shadow = read_probe_title(connection).await?;
    let backend_after_restore = backend_pid(connection).await?;
    Ok((restored_schema, public_shadow, backend_after_restore))
}

fn sqlstate(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map_or_else(String::new, std::borrow::Cow::into_owned)
}

async fn run_sqlx_probe(url: &str) -> Result<Vec<String>, sqlx::Error> {
    let pool = PgPoolOptions::new().max_connections(1).connect(url).await?;
    let mut connection = pool.acquire().await?;
    let pid = backend_pid(&mut connection).await?;
    assert!(pid > 0, "backend identity must be nonzero");
    let current_schema = prepare_named_schema(&mut connection).await?;

    let mut transaction = connection.begin().await?;
    sqlx::query("INSERT INTO compat_sqlx_probe (id, title) VALUES ($1, $2)")
        .bind(1_i32)
        .bind("alpha")
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;

    let (catalog, named_catalog): (String, String) = sqlx::query_as(
        "SELECT table_name, table_schema FROM information_schema.tables \
         WHERE table_name = $1 AND table_schema = $2",
    )
    .bind("compat_sqlx_probe")
    .bind("compat_sqlx_named")
    .fetch_one(&mut *connection)
    .await?;
    let prepared = read_probe_title(&mut connection).await?;
    let named_shadow = read_probe_title(&mut connection).await?;

    let mut rolled_back = connection.begin().await?;
    sqlx::query("INSERT INTO compat_sqlx_probe (id, title) VALUES ($1, $2)")
        .bind(2_i32)
        .bind("beta")
        .execute(&mut *rolled_back)
        .await?;
    rolled_back.rollback().await?;
    let row_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM compat_sqlx_probe")
        .fetch_one(&mut *connection)
        .await?;

    let joined: String = sqlx::query_scalar(
        "SELECT left_row.title FROM compat_sqlx_probe AS left_row \
         JOIN compat_sqlx_probe AS right_row ON left_row.id = right_row.id \
         WHERE right_row.id = $1",
    )
    .bind(1_i32)
    .fetch_one(&mut *connection)
    .await?;

    let duplicate = sqlx::query("INSERT INTO compat_sqlx_probe (id, title) VALUES ($1, $2)")
        .bind(3_i32)
        .bind("alpha")
        .execute(&mut *connection)
        .await
        .expect_err("duplicate unique value should fail");
    let after_duplicate = read_probe_title(&mut connection).await?;
    assert_eq!(pid, backend_pid(&mut connection).await?);
    let missing = sqlx::query("SELECT title FROM compat_sqlx_missing")
        .execute(&mut *connection)
        .await
        .expect_err("missing relation should fail");
    let after_missing = read_probe_title(&mut connection).await?;
    assert_eq!(pid, backend_pid(&mut connection).await?);
    let (restored_schema, public_shadow, backend_after_restore) =
        restore_public_schema(&mut connection).await?;
    assert_eq!(pid, backend_after_restore);

    Ok(vec![
        format!("sqlx_catalog={catalog}"),
        format!("sqlx_prepared={prepared}"),
        format!("sqlx_transaction_row_count={row_count}"),
        format!("sqlx_duplicate_sqlstate={}", sqlstate(&duplicate)),
        format!("sqlx_missing_sqlstate={}", sqlstate(&missing)),
        format!("sqlx_joined={joined}"),
        format!("sqlx_after_duplicate={after_duplicate}"),
        format!("sqlx_after_missing={after_missing}"),
        "sqlx_same_session=true".to_owned(),
        format!("sqlx_current_schema={current_schema}"),
        format!("sqlx_named_catalog={named_catalog}"),
        format!("sqlx_named_shadow={named_shadow}"),
        format!("sqlx_public_shadow={public_shadow}"),
        format!("sqlx_restored_schema={restored_schema}"),
    ])
}

#[test]
fn should_validate_sqlx_read_model_probe() {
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
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(60), run_sqlx_probe(&url)).await;
        server.shutdown().await;

        // Assert
        let observed = result
            .expect("sqlx probe should finish before the hang guard")
            .unwrap_or_else(|error| panic!("sqlx probe failed: {error}"));
        let expected = [
            "sqlx_catalog=compat_sqlx_probe",
            "sqlx_prepared=alpha",
            "sqlx_transaction_row_count=1",
            "sqlx_duplicate_sqlstate=23505",
            "sqlx_missing_sqlstate=42P01",
            "sqlx_joined=alpha",
            "sqlx_after_duplicate=alpha",
            "sqlx_after_missing=alpha",
            "sqlx_same_session=true",
            "sqlx_current_schema=compat_sqlx_named",
            "sqlx_named_catalog=compat_sqlx_named",
            "sqlx_named_shadow=alpha",
            "sqlx_public_shadow=public-shadow",
            "sqlx_restored_schema=public",
        ];
        assert_eq!(observed, expected);
    });
}
