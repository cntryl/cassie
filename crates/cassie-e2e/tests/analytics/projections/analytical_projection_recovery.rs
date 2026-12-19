use cassie::app::Cassie;
use cassie::app::CassieSession;
use cassie::executor::set_materialized_projection_maintenance_failure_point;
use cassie::types::Value;
use cassie_storage::adapter::set_materialized_projection_debt_persistence_failure_point;

static MATERIALIZED_PROJECTION_FAILPOINT_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

use super::support_sql as support;
use support::*;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn setup_source_and_projection(cassie: Cassie) -> (Cassie, CassieSession) {
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE analytical_debt_source (tenant TEXT, amount INT)",
            vec![],
        )
        .expect("create source");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO analytical_debt_source (tenant, amount) VALUES ('acme', 10)",
            vec![],
        )
        .expect("seed source");
    cassie
        .execute_sql(
            &session,
            "CREATE MATERIALIZED PROJECTION analytical_debt WITH (analytical = true) AS SELECT tenant, amount FROM analytical_debt_source",
            vec![],
        )
        .expect("create projection");
    (cassie, session)
}

#[test]
fn should_replay_materialized_projection_debt_after_post_commit_stale_failure() {
    // Arrange
    use_local_storage();
    let _failpoint_guard = MATERIALIZED_PROJECTION_FAILPOINT_GUARD.lock().unwrap();
    let path = data_dir("analytical_projection_maintenance_debt");

    runtime().block_on(async {
        let (cassie, session) = setup_source_and_projection(
            Cassie::new_with_data_dir(&path).expect("create persistent Cassie"),
        );
        // Act
        cassie
            .execute_sql(&session, "BEGIN", vec![])
            .expect("begin transaction");
        let insert = cassie
            .execute_sql(
                &session,
                "INSERT INTO analytical_debt_source (tenant, amount) VALUES ('acme', 20)",
                vec![],
            )
            .expect("stage write");
        set_materialized_projection_maintenance_failure_point(true);
        let commit = cassie
            .execute_sql(&session, "COMMIT", vec![])
            .expect("base commit remains successful");
        let debt = cassie
            .execute_sql(
                &session,
                "SELECT artifact, target_generation, retry_count, last_error, fallback_reason FROM pg_catalog.pg_maintenance_debt WHERE collection = 'postgres.public.analytical_debt_source'",
                vec![],
            )
            .expect("read maintenance debt");
        let before_restart = cassie
            .execute_sql(
                &session,
                "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                vec![],
            )
            .expect("read source fallback");
        let before_restart_metrics = cassie.metrics();
        drop(cassie);

        let restarted = Cassie::new_with_data_dir(&path).expect("restart cassie");
        restarted.startup().expect("restart startup");
        let restarted_session = restarted.create_session("tester", None);
        let restarted_debt = restarted
            .execute_sql(
                &restarted_session,
                "SELECT artifact FROM pg_catalog.pg_maintenance_debt WHERE collection = 'postgres.public.analytical_debt_source'",
                vec![],
            )
            .expect("read replayed debt");
        let projection = restarted
            .execute_sql(
                &restarted_session,
                "SELECT state FROM pg_catalog.pg_materialized_projections WHERE projection_name = 'postgres.public.analytical_debt'",
                vec![],
            )
            .expect("read projection state");
        let after_restart = restarted
            .execute_sql(
                &restarted_session,
                "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                vec![],
            )
            .expect("read source after restart");
        let after_restart_metrics = restarted.metrics();

        // Assert
        assert_eq!(insert.command(), "INSERT 0 1");
        assert_eq!(commit.command(), "COMMIT");
        assert_eq!(before_restart.rows().len(), 2);
        assert_eq!(
            before_restart_metrics["projections"]["last_fallback_reason"].as_str(),
            Some("maintenance_pending")
        );
        assert_eq!(debt.rows().len(), 1);
        assert_eq!(
            debt.rows()[0],
            vec![
                Value::String("materialized_projection".to_string()),
                Value::Int64(2),
                Value::Int64(1),
                Value::String(
                    "materialized_projection maintenance failed (details redacted)".to_string(),
                ),
                Value::String("maintenance_pending".to_string()),
            ]
        );
        assert_eq!(restarted_debt.rows(), [] as [std::vec::Vec<cassie::types::Value>; 0]);
        assert_eq!(
            projection.rows(),
            vec![vec![Value::String("stale".to_string())]]
        );
        assert_eq!(after_restart.rows().len(), 2);
        assert_eq!(
            after_restart_metrics["projections"]["last_fallback_reason"].as_str(),
            Some("stale-or-unverified")
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_retain_projection_fallback_when_debt_detail_persistence_is_interrupted() {
    // Arrange
    use_local_storage();
    let _failpoint_guard = MATERIALIZED_PROJECTION_FAILPOINT_GUARD.lock().unwrap();
    let path = data_dir("analytical_projection_debt_persistence_interrupted");

    runtime().block_on(async {
            let (cassie, session) = setup_source_and_projection(
                Cassie::new_with_data_dir(&path).expect("create persistent Cassie"),
            );
            set_materialized_projection_maintenance_failure_point(true);
            set_materialized_projection_debt_persistence_failure_point(true);

            // Act
            let insert = cassie.execute_sql(
                &session,
                "INSERT INTO analytical_debt_source (tenant, amount) VALUES ('acme', 20)",
                vec![],
            );
            let debt_before_restart = cassie
                .execute_sql(
                    &session,
                    "SELECT artifact FROM pg_catalog.pg_maintenance_debt WHERE collection = 'postgres.public.analytical_debt_source'",
                    vec![],
                )
                .unwrap();
            let rows_before_restart = cassie
                .execute_sql(
                    &session,
                    "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                    vec![],
                )
                .unwrap();
            cassie.shutdown();
            drop(cassie);
            let restarted = Cassie::new_with_data_dir(&path).unwrap();
            restarted.startup().unwrap();
            let restarted_session = restarted.create_session("tester", None);
            let debt_after_restart = restarted
                .execute_sql(
                    &restarted_session,
                    "SELECT artifact FROM pg_catalog.pg_maintenance_debt WHERE collection = 'postgres.public.analytical_debt_source'",
                    vec![],
                )
                .unwrap();
            let rows_after_restart = restarted
                .execute_sql(
                    &restarted_session,
                    "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                    vec![],
                )
                .unwrap();
            restarted
                .execute_sql(
                    &restarted_session,
                    "REFRESH MATERIALIZED PROJECTION analytical_debt",
                    vec![],
                )
                .unwrap();
            let rows_after_refresh = restarted
                .execute_sql(
                    &restarted_session,
                    "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                    vec![],
                )
                .unwrap();

            // Assert
            assert_eq!(insert.unwrap().command(), "INSERT 0 1");
            assert_eq!(
                debt_before_restart.rows(),
                vec![vec![Value::String("materialized_projection".to_string())]]
            );
            assert_eq!(debt_after_restart.rows(), [] as [std::vec::Vec<cassie::types::Value>; 0]);
            assert_eq!(
                rows_before_restart.rows(),
                vec![
                    vec![Value::String("acme".to_string()), Value::Int64(10)],
                    vec![Value::String("acme".to_string()), Value::Int64(20)],
                ]
            );
            assert_eq!(rows_after_restart.rows(), rows_before_restart.rows());
            assert_eq!(rows_after_refresh.rows(), rows_before_restart.rows());

            restarted.shutdown();
            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_reject_analytical_projection_with_mismatched_source_generation() {
    // Arrange
    runtime().block_on(async {
        let (cassie, session) = setup_source_and_projection(
            support::new_in_memory_cassie().expect("create in-memory Cassie"),
        );
        let mut projection = cassie
            .catalog
            .get_materialized_projection("analytical_debt")
            .expect("projection metadata");
        projection.versions[0]
            .source_generations
            .as_mut()
            .expect("built version evidence")
            .get_mut("postgres.public.analytical_debt_source")
            .expect("source evidence")
            .generation = 0;
        cassie.midge.put_projection_metadata(&projection).unwrap();
        cassie.catalog.register_projection_metadata(projection);

        // Act
        let result = cassie
            .execute_sql(
                &session,
                "SELECT tenant, amount FROM analytical_debt_source ORDER BY amount",
                vec![],
            )
            .unwrap();

        // Assert
        assert_eq!(result.rows().len(), 1);
        assert_eq!(result.rows()[0][1], Value::Int64(10));
        assert_eq!(
            cassie.metrics()["projections"]["last_fallback_reason"].as_str(),
            Some("stale-or-unverified")
        );
    });
}

#[test]
fn should_use_base_rows_for_a_legacy_projection_until_refresh() {
    // Arrange
    let path = data_dir("legacy_analytical_projection_evidence");
    let open = || {
        Cassie::new_local_with_data_dir_and_config(
            &path,
            cassie::config::CassieRuntimeConfig::default(),
        )
        .expect("open local Cassie")
    };
    runtime().block_on(async {
        let (cassie, _) = setup_source_and_projection(open());
        let mut projection = cassie
            .catalog
            .get_materialized_projection("analytical_debt")
            .expect("projection metadata");
        projection.source_generations = projection.versions[0]
            .source_generations
            .take()
            .expect("built version evidence")
            .into_iter()
            .map(|(source, evidence)| (source, evidence.generation))
            .collect();
        cassie.midge.put_projection_metadata(&projection).unwrap();
        cassie.shutdown();
        drop(cassie);

        // Act
        let reopened = open();
        reopened.startup().unwrap();
        let session = reopened.create_session("reader", None);
        let legacy_rows = reopened
            .execute_sql(
                &session,
                "SELECT amount FROM analytical_debt_source ORDER BY amount",
                vec![],
            )
            .unwrap();
        let legacy_metrics = reopened.metrics();
        reopened
            .execute_sql(
                &session,
                "REFRESH MATERIALIZED PROJECTION analytical_debt",
                vec![],
            )
            .unwrap();
        let refreshed_rows = reopened
            .execute_sql(
                &session,
                "SELECT amount FROM analytical_debt_source WHERE amount >= 10 ORDER BY amount",
                vec![],
            )
            .unwrap();
        let refreshed_metrics = reopened.metrics();
        reopened.shutdown();
        drop(reopened);
        std::fs::remove_dir_all(&path).expect("remove local fixture");

        // Assert
        assert_eq!(legacy_rows.rows(), vec![vec![Value::Int64(10)]]);
        assert_eq!(refreshed_rows.rows(), legacy_rows.rows());
        assert_eq!(
            legacy_metrics["projections"]["last_fallback_reason"].as_str(),
            Some("stale-or-unverified")
        );
        assert_eq!(
            refreshed_metrics["projections"]["mixed_execution_optimized"].as_u64(),
            legacy_metrics["projections"]["mixed_execution_optimized"]
                .as_u64()
                .map(|count| count + 1)
        );
    });
}
