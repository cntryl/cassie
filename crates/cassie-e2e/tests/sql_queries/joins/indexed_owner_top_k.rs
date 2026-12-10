//! The selective aliased page uses the ordinary pgwire execution entry.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use tokio_postgres::types::Type;

const QUERY: &str = "SELECT o.id, u.name, o.total FROM users u JOIN orders_1 o ON u.user_key = o.owner WHERE u.user_key = 0 ORDER BY o.id LIMIT 50";

#[test]
fn should_read_the_selective_aliased_join_page_within_64_mib() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            // Arrange
            let mut config = CassieRuntimeConfig {
                password: crate::support_sql::test_root_password().to_owned(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.query_memory_budget_bytes = 64 * 1024 * 1024;
            config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let session = cassie.create_session("root", None);
            seed(&cassie, &session);
            let before = cassie.runtime().snapshot().joins;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut driver = tokio_postgres::Config::new();
            driver
                .host("127.0.0.1")
                .port(listener.local_addr().unwrap().port())
                .user("root")
                .password(&config.password)
                .dbname("postgres");
            let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
            let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config,
                Arc::clone(&shutdown),
            ));

            // Act
            let (client, connection) = driver.connect(tokio_postgres::NoTls).await.unwrap();
            let connection = tokio::spawn(connection);
            let prepared = client.prepare(QUERY).await.unwrap();
            let rows = tokio::time::timeout(Duration::from_secs(20), client.query(&prepared, &[]))
                .await
                .expect("the join completes")
                .expect("the selective page fits 64 MiB");
            let after = cassie.runtime().snapshot().joins;

            // Assert
            let types = prepared
                .columns()
                .iter()
                .map(tokio_postgres::Column::type_)
                .collect::<Vec<_>>();
            assert_eq!(types, [&Type::TEXT, &Type::TEXT, &Type::INT4]);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get::<_, &str>(0), "o000000");
            assert_eq!(rows[0].get::<_, &str>(1), "owner-000000");
            assert_eq!(rows[0].get::<_, i32>(2), -48);
            assert_eq!(after.last_strategy, "indexed_owner_top_k");
            assert_eq!(
                after.left_input_rows_total - before.left_input_rows_total,
                1
            );
            assert_eq!(
                after.right_input_rows_total - before.right_input_rows_total,
                1
            );

            drop(client);
            connection.await.unwrap().unwrap();
            shutdown.request();
            server.await.unwrap().unwrap();
        });
}

fn seed(cassie: &Cassie, session: &CassieSession) {
    let execute = |sql: &str| {
        cassie.execute_sql(session, sql, vec![]).unwrap();
    };
    execute("CREATE TABLE users (user_key INTEGER PRIMARY KEY, name TEXT NOT NULL)");
    insert_batches(execute, "users", 10_001, |sql, index| {
        write!(sql, "({index},'owner-{index:06}')").unwrap();
    });
    execute("CREATE TABLE orders_1 (id TEXT PRIMARY KEY, owner INTEGER NOT NULL, total INTEGER NOT NULL)");
    execute("CREATE INDEX orders_1_owner_id ON orders_1 (owner, id)");
    insert_batches(execute, "orders_1", 10_000, |sql, index| {
        let owner = if index == 0 { 0 } else { index + 1 };
        let total = index % 97 - 48;
        write!(sql, "('o{index:06}',{owner},{total})").unwrap();
    });
}

fn insert_batches(
    execute: impl Fn(&str),
    table: &str,
    rows: i32,
    mut insert: impl FnMut(&mut String, i32),
) {
    const BATCH: i32 = 500;
    for start in (0..rows).step_by(500) {
        let mut sql = format!("INSERT INTO {table} VALUES ");
        for index in start..(start + BATCH).min(rows) {
            if index != start {
                sql.push(',');
            }
            insert(&mut sql, index);
        }
        execute(&sql);
    }
}
