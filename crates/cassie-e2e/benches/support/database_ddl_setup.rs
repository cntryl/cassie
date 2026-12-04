//! Database provisioning through pgwire with independent database owners.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::app::{Cassie, CassieError};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::shutdown::Shutdown;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, NoTls};

use crate::{performance_benchmarks::FixtureClass, stress, workloads};

const TABLE_COUNT: usize = 160;
const COLUMN_TABLE_COUNT: usize = 4;
const INDEX_TABLES: [usize; 4] = [0, 10, 20, 30];
const GRAPHS: [&str; 3] = ["social", "review_graph", "audit_graph"];
const QUERY_DEADLINE: Duration = Duration::from_secs(90);
const ADMIN_DATABASE: &str = "postgres";

struct Case {
    scale: &'static str,
    retained: usize,
    retired: usize,
    clients: usize,
}

const CASES: [Case; 5] = [
    Case {
        scale: "no_live_peers",
        retained: 0,
        retired: 0,
        clients: 1,
    },
    Case {
        scale: "after_9_churn",
        retained: 0,
        retired: 9,
        clients: 1,
    },
    Case {
        scale: "after_9_live",
        retained: 9,
        retired: 0,
        clients: 1,
    },
    Case {
        scale: "parallel_4",
        retained: 0,
        retired: 0,
        clients: 4,
    },
    Case {
        scale: "parallel_9",
        retained: 0,
        retired: 0,
        clients: 9,
    },
];

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    for profile in CASES {
        let case = stress::StressCase::new("database_schema_setup", profile.scale)
            .runtime_contract(
                stress::FixtureDeclaration::new(
                    FixtureClass::Scaling,
                    TABLE_COUNT,
                    format!(
                        "tier5_scaling_lifecycle/database_schema_setup/{}",
                        profile.scale
                    ),
                ),
                stress::OperationUnit::Workflow,
            )
            .parameter("tables_per_database", TABLE_COUNT.to_string())
            .parameter("retained_databases", profile.retained.to_string())
            .parameter("prior_create_drop_cycles", profile.retired.to_string())
            .metadata("storage_mode", "memory")
            .metadata("measurement_shape", "pgwire_create_connect_apply_schema");
        if runner.is_enabled(&case) {
            measure_case(runner, case, &profile);
        }
    }
}

fn measure_case(runner: &mut stress::CassieStressRunner, case: stress::StressCase, profile: &Case) {
    let setup_started = Instant::now();
    let runtime = workloads::runtime();
    let fixture = runtime.block_on(Fixture::open());
    let peers: Vec<_> = (0..profile.retained)
        .map(|index| format!("peer_{index}"))
        .collect();
    runtime.block_on(async {
        for index in 0..profile.retired {
            let database = fixture.provision(format!("retired_{index}")).await;
            database.verify().await;
            fixture.remove(database).await;
        }
        for name in &peers {
            let database = fixture.provision(name.clone()).await;
            database.verify().await;
            database.connection.close().await;
        }
    });

    let target_names: Vec<_> = (0..profile.clients)
        .map(|index| format!("target_{index}"))
        .collect();
    let previous = RefCell::new(Vec::new());
    let verify_and_remove = || {
        let databases = std::mem::take(&mut *previous.borrow_mut());
        runtime.block_on(fixture.verify_and_remove(databases));
    };
    let case = case
        .metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().to_string(),
        )
        .runtime_evidence({
            let cassie = Arc::clone(&fixture.cassie);
            move || cassie.metrics()
        });
    runner.measure_batch_with_setup(
        case,
        u64::try_from(profile.clients).expect("client count fits u64"),
        verify_and_remove,
        |()| {
            let databases = runtime.block_on(fixture.provision_parallel(&target_names));
            let completed = databases.len();
            *previous.borrow_mut() = databases;
            completed
        },
    );
    verify_and_remove();
    runtime.block_on(async {
        for name in peers {
            let connection = fixture.connect(&name).await;
            fixture.remove(Database { name, connection }).await;
        }
        fixture.shutdown().await;
    });
}

struct Fixture {
    cassie: Arc<Cassie>,
    client_config: Config,
    shutdown: Arc<Shutdown>,
    server: JoinHandle<Result<(), CassieError>>,
    ddl: SchemaScript,
}

impl Fixture {
    async fn open() -> Self {
        let mut config = CassieRuntimeConfig {
            password: uuid::Uuid::new_v4().to_string(),
            ..CassieRuntimeConfig::default()
        };
        config.limits.max_password_auth_workers = 16;
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Arc::new(
            Cassie::new_in_memory_with_config(config.clone()).expect("in-memory DDL benchmark"),
        );
        cassie.startup().expect("start DDL benchmark engine");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind pgwire listener");
        let port = listener.local_addr().expect("bound pgwire address").port();
        let mut client_config = Config::new();
        client_config
            .host("127.0.0.1")
            .port(port)
            .user("root")
            .password(&config.password)
            .ssl_mode(tokio_postgres::config::SslMode::Disable);
        let shutdown = Arc::new(Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config,
            Arc::clone(&shutdown),
        ));
        Self {
            cassie,
            client_config,
            shutdown,
            server,
            ddl: SchemaScript::new(),
        }
    }

    async fn connect(&self, name: &str) -> Connection {
        let (client, driver) = self
            .client_config
            .clone()
            .dbname(name)
            .connect(NoTls)
            .await
            .unwrap_or_else(|error| panic!("connect to benchmark database {name}: {error:?}"));
        let driver = tokio::spawn(async move { driver.await.expect("drive pgwire connection") });
        Connection { client, driver }
    }

    async fn provision(&self, name: String) -> Database {
        let admin = self.connect(ADMIN_DATABASE).await;
        admin.execute(&format!("CREATE DATABASE {name}")).await;
        admin.close().await;
        let connection = self.connect(&name).await;
        for statement in &self.ddl.create {
            connection.execute(statement).await;
        }
        Database { name, connection }
    }

    async fn provision_parallel(&self, names: &[String]) -> Vec<Database> {
        tokio::time::timeout(
            QUERY_DEADLINE,
            futures_util::future::join_all(names.iter().cloned().map(|name| self.provision(name))),
        )
        .await
        .expect("complete independent schema setups")
    }

    async fn verify_and_remove(&self, databases: Vec<Database>) {
        for database in databases {
            database.verify().await;
            self.remove(database).await;
        }
    }

    async fn remove(&self, database: Database) {
        for statement in &self.ddl.drop {
            database.connection.execute(statement).await;
        }
        database.connection.close().await;
        let admin = self.connect(ADMIN_DATABASE).await;
        admin
            .execute(&format!("DROP DATABASE {}", database.name))
            .await;
        assert!(
            self.cassie.catalog.get_database(&database.name).is_none(),
            "database was retired"
        );
        admin.close().await;
    }

    async fn shutdown(self) {
        self.shutdown.request();
        tokio::time::timeout(QUERY_DEADLINE, self.server)
            .await
            .expect("pgwire shutdown deadline")
            .expect("pgwire task")
            .expect("pgwire shutdown");
        self.cassie.shutdown();
    }
}

struct Database {
    name: String,
    connection: Connection,
}

impl Database {
    async fn verify(&self) {
        self.connection
            .execute("INSERT INTO person VALUES (1), (2)")
            .await;
        self.connection
            .execute("INSERT INTO knows VALUES (1, 1, 2)")
            .await;
        self.connection
            .execute("INSERT INTO projection_157 VALUES (1, 5, 'witness')")
            .await;
        let target: i64 = self
            .connection
            .client
            .query_one(
                "SELECT * FROM GRAPH_TABLE (social MATCH (s IS person WHERE s.id = 1) \
             -[IS knows]-> (t IS person) COLUMNS (t.id AS id)) AS g",
                &[],
            )
            .await
            .expect("read the provisioned property graph")
            .get(0);
        assert_eq!(target, 2);
        let label: String = self
            .connection
            .client
            .query_one("SELECT label FROM projection_157 WHERE id = 1", &[])
            .await
            .expect("read the provisioned column table")
            .get(0);
        assert_eq!(label, "witness");
    }
}

struct Connection {
    client: Client,
    driver: JoinHandle<()>,
}

impl Connection {
    async fn execute(&self, sql: &str) {
        self.client
            .batch_execute(sql)
            .await
            .unwrap_or_else(|error| panic!("benchmark statement {sql:?}: {error:?}"));
    }

    async fn close(self) {
        drop(self.client);
        tokio::time::timeout(QUERY_DEADLINE, self.driver)
            .await
            .expect("pgwire close deadline")
            .expect("pgwire client task");
    }
}

struct SchemaScript {
    create: Vec<String>,
    drop: Vec<String>,
}

impl SchemaScript {
    fn new() -> Self {
        let mut create = vec![
            "CREATE TABLE IF NOT EXISTS person (id BIGINT PRIMARY KEY)".into(),
            "CREATE TABLE IF NOT EXISTS knows (id BIGINT PRIMARY KEY, a BIGINT NOT NULL, b BIGINT NOT NULL)".into(),
        ];
        let mut drop: Vec<_> = GRAPHS
            .iter()
            .map(|name| format!("DROP PROPERTY GRAPH {name}"))
            .collect();
        let projections = TABLE_COUNT - create.len();
        for index in 0..projections {
            let storage = if index >= projections - COLUMN_TABLE_COUNT {
                " WITH (storage = column_store)"
            } else {
                ""
            };
            create.push(format!(
                "CREATE TABLE IF NOT EXISTS projection_{index:03} (id BIGINT PRIMARY KEY, tenant BIGINT NOT NULL, label TEXT){storage}"
            ));
        }
        for index in INDEX_TABLES {
            create.push(format!(
                "CREATE INDEX IF NOT EXISTS projection_{index:03}_tenant_idx ON projection_{index:03} (tenant)"
            ));
        }
        for graph in GRAPHS {
            create.push(format!(
                "CREATE PROPERTY GRAPH {graph} \
                 VERTEX TABLES (person AS p KEY (id) LABEL person PROPERTIES (id)) \
                 EDGE TABLES (knows AS k KEY (id) SOURCE KEY (a) REFERENCES p (id) \
                 DESTINATION KEY (b) REFERENCES p (id) LABEL knows PROPERTIES (id))"
            ));
        }
        drop.extend(
            (0..projections)
                .rev()
                .map(|index| format!("DROP TABLE projection_{index:03}")),
        );
        drop.extend(["DROP TABLE knows".into(), "DROP TABLE person".into()]);
        Self { create, drop }
    }
}
