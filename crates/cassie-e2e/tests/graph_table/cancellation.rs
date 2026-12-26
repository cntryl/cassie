//! Cancellation at the traversal loop itself, and release of query memory after failures.

use crate::graph_table_world::{link, node, Link, Node, World};
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::controls::test_pause::scoring::QueryScoringTestBoundary;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use std::time::Duration;

const TRAVERSAL: &str = "SELECT * FROM GRAPH_TABLE (g MATCH (s IS node) \
                         -[IS link]->{1,3} (t IS node) \
                         COLUMNS (s.num AS s, t.num AS t)) AS t";

fn complete(count: i64) -> (Vec<Node>, Vec<Link>) {
    let nodes = (1..=count).map(node).collect();
    let mut links = Vec::new();
    for from in 1..=count {
        for to in 1..=count {
            if from != to {
                let number = i64::try_from(links.len()).expect("few links") + 1;
                links.push(link(number, from, to));
            }
        }
    }
    (nodes, links)
}

fn live_reservations(world: &World) -> u64 {
    world.fixture.cassie.metrics()["query"]["current_accounted_memory_bytes"]
        .as_u64()
        .expect("current accounted memory")
}

fn state(error: &CassieError) -> String {
    error.sql_state().to_owned()
}

/// The outcome of `sql` when it is canceled at the first iteration of its search loop.
fn canceled_in_the_search_loop(world: &World, sql: &str) -> String {
    let mut cancellation = QueryCancellationHandle::new();
    let (selected, resume) =
        cancellation.pause_after_scored_candidate(QueryScoringTestBoundary::GraphTraversal);

    let outcome = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            world.fixture.cassie.execute_sql_with_cancellation(
                &world.fixture.session,
                sql,
                vec![],
                &cancellation,
            )
        });
        selected
            .recv_timeout(Duration::from_secs(10))
            .expect("the search loop reaches its first iteration");
        cancellation.cancel();
        resume.send(()).expect("resume the traversal");
        worker.join().expect("worker finishes")
    });

    match outcome {
        Ok(_) => panic!("a canceled traversal returns no rows"),
        Err(error) => state(&error),
    }
}

#[test]
fn should_cancel_a_traversal_paused_inside_the_search_loop() {
    // Arrange
    let (nodes, links) = complete(4);
    let world = World::simple(&nodes, &links);

    // Act
    let state = canceled_in_the_search_loop(&world, TRAVERSAL);

    // Assert
    assert_eq!(state, "57014");
    assert_eq!(live_reservations(&world), 0);
}

#[test]
fn should_cancel_a_shortest_search_paused_inside_its_loop() {
    // Arrange
    let (nodes, links) = complete(4);
    let world = World::simple(&nodes, &links);
    let shortest = TRAVERSAL.replace("COLUMNS", "KEEP ANY SHORTEST PATH COLUMNS");

    // Act
    let state = canceled_in_the_search_loop(&world, &shortest);

    // Assert
    assert_eq!(state, "57014");
    assert_eq!(live_reservations(&world), 0);
}

#[test]
fn should_release_query_memory_after_a_budget_failure() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = 1024 * 1024;
    let (nodes, links) = complete(6);
    let world = World::limited(config, &nodes, &links);
    let heavy = "SELECT * FROM GRAPH_TABLE (g MATCH (s IS node) -[IS link]->{1,7} (t IS node) \
                 COLUMNS (s.num AS s, t.num AS t)) AS t";

    // Act
    let outcome = world.fixture.execute(heavy);

    // Assert
    let state = match outcome {
        Ok(_) => panic!("a statement over its budget returned rows"),
        Err(error) => state(&error),
    };
    assert_eq!(state, "54000");
    assert_eq!(live_reservations(&world), 0);
}

#[test]
fn should_release_query_memory_after_a_shortest_search_exceeds_its_budget() {
    // Arrange
    let world = crate::graph_table_resources::limited(12, 512 * 1024);
    let shortest = |most: u32| {
        format!(
            "SELECT * FROM GRAPH_TABLE (g MATCH (s IS node) -[IS link]->{{1,9}} \
             (t IS node WHERE t.num < 0) KEEP SHORTEST {most} PATHS COLUMNS (s.num AS s)) AS t"
        )
    };

    // Act
    let few = world.fixture.rows(&shortest(1));
    let many = crate::graph_table_resources::failure(&world, &shortest(100_000));

    // Assert: no path is a result, so only the search itself holds memory.
    assert_eq!(few.len(), 0);
    assert_eq!(state(&many), "54000");
    assert_eq!(live_reservations(&world), 0);
}

#[test]
fn should_release_query_memory_after_a_pre_traversal_cancellation() {
    // Arrange
    let (nodes, links) = complete(4);
    let world = World::simple(&nodes, &links);
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();

    // Act
    let outcome = world.fixture.cassie.execute_sql_with_cancellation(
        &world.fixture.session,
        TRAVERSAL,
        vec![],
        &cancellation,
    );

    // Assert
    assert!(outcome.is_err());
    assert_eq!(live_reservations(&world), 0);
}

#[test]
fn should_cancel_a_selection_paused_before_its_final_sort() {
    // Arrange
    let (nodes, links) = complete(4);
    let world = World::simple(&nodes, &links);
    let sql = "SELECT * FROM GRAPH_TABLE (g MATCH (s IS node) -[IS link]->{1,3} (t IS node) \
               KEEP SHORTEST 2 PATHS COLUMNS (s.num AS s, t.num AS t)) AS t";
    let mut cancellation = QueryCancellationHandle::new();
    let (selected, resume) =
        cancellation.pause_after_scored_candidate(QueryScoringTestBoundary::GraphSelection);

    // Act
    let outcome = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            world.fixture.cassie.execute_sql_with_cancellation(
                &world.fixture.session,
                sql,
                vec![],
                &cancellation,
            )
        });
        selected
            .recv_timeout(Duration::from_secs(10))
            .expect("the selector reaches its final sort");
        cancellation.cancel();
        resume.send(()).expect("resume the selector");
        worker.join().expect("worker finishes")
    });

    // Assert
    let state = match outcome {
        Ok(_) => panic!("a canceled selection returns no rows"),
        Err(error) => state(&error),
    };
    assert_eq!(state, "57014");
    assert_eq!(live_reservations(&world), 0);
}
