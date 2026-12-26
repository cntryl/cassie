use super::*;
#[test]
fn should_reuse_cf2_cached_plan_after_restart_without_l1_state() {
    // Arrange
    use_local_storage();
    let path = data_dir("reuse_after_restart");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        {
            let cassie = Cassie::new_with_data_dir(&path).unwrap();
            cassie.startup().unwrap();

            let collection =
                canonical_relation_name("postgres", "public", "plan_cache_restart_docs");
            let schema = Schema {
                fields: vec![FieldSchema {
                    name: "title".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            };

            cassie
                .midge
                .create_collection(&collection, schema.clone())
                .unwrap();
            cassie.catalog.register_collection(
                &collection,
                schema
                    .fields
                    .iter()
                    .map(|field| (field.name.clone(), field.data_type.clone()))
                    .collect(),
            );
            cassie
                .ingest_document(&collection, serde_json::json!({"title": "alpha"}))
                .unwrap();

            let session = cassie.create_session("alice", None);

            let first = cassie
                .execute_sql(
                    &session,
                    "SELECT title FROM plan_cache_restart_docs WHERE title = 'alpha'",
                    vec![],
                )
                .unwrap();
            let second = cassie
                .execute_sql(
                    &session,
                    "SELECT title FROM plan_cache_restart_docs WHERE title = 'alpha'",
                    vec![],
                )
                .unwrap();

            assert_eq!(first.rows().len(), 1);
            assert_eq!(second.rows().len(), 1);
            cassie.shutdown();
        }

        let restarted = Cassie::new_with_data_dir(&path).unwrap();
        restarted.startup().unwrap();
        let session = restarted.create_session("alice", None);

        // Act
        let result = restarted
            .execute_sql(
                &session,
                "SELECT title FROM plan_cache_restart_docs WHERE title = 'alpha'",
                vec![],
            )
            .unwrap();
        let metrics = restarted.metrics();

        // Assert
        assert_eq!(result.rows().len(), 1);
        assert_eq!(metrics["plan_cache"]["hits"].as_u64(), Some(1));
        assert_eq!(metrics["plan_cache"]["misses"].as_u64(), Some(0));

        let _ = std::fs::remove_dir_all(path);
    });
}

/// Plan-cache hits and misses of the first `read` after a restart, once 200
/// rows were inserted, `after_inserts` ran and the plan was stored.
pub(super) fn first_read_after_restart(name: &str, after_inserts: &[&str]) -> (u64, u64) {
    let path = data_dir(name);
    let read = "SELECT title FROM grown_docs WHERE id = 7";
    let open = || {
        let cassie = Cassie::new_with_data_dir(&path).expect("open");
        cassie.startup().expect("start");
        let session = cassie.create_session("alice", None);
        (cassie, session)
    };
    {
        let (cassie, session) = open();
        let run = |sql: &str| {
            cassie
                .execute_sql(&session, sql, vec![])
                .unwrap_or_else(|error| panic!("{sql}: {error}"))
        };
        run("CREATE TABLE grown_docs (id INT PRIMARY KEY, title TEXT NOT NULL)");
        let rows = (0..200)
            .map(|id| format!("({id}, 'doc {id}')"))
            .collect::<Vec<_>>()
            .join(", ");
        run(&format!("INSERT INTO grown_docs VALUES {rows}"));
        for sql in after_inserts {
            run(sql);
        }
        for _ in 0..2 {
            assert_eq!(run(read).rows().len(), 1);
        }
        cassie.shutdown();
    }
    let (restarted, session) = open();
    let result = restarted.execute_sql(&session, read, vec![]).expect("read");
    assert_eq!(
        result.rows()[0],
        [cassie::types::Value::String("doc 7".to_owned())]
    );
    let plans = restarted.metrics()["plan_cache"].clone();
    let _ = std::fs::remove_dir_all(path);
    let count = |name: &str| plans[name].as_u64().expect("plan cache counter");
    (count("hits"), count("misses"))
}

#[test]
fn should_reuse_a_stored_plan_after_restart_while_statistics_are_current() {
    // Arrange
    use_local_storage();
    let build_statistics = ["CREATE INDEX grown_docs_title ON grown_docs (title)"];

    // Act
    let (hits, misses) = first_read_after_restart("restart_current_statistics", &build_statistics);

    // Assert
    assert_eq!((hits, misses), (1, 0));
}

#[test]
fn should_plan_again_after_restart_from_newly_built_statistics() {
    // Arrange
    use_local_storage();

    // Act
    let (hits, misses) = first_read_after_restart("restart_new_statistics", &[]);

    // Assert
    assert_eq!((hits, misses), (0, 1));
}
