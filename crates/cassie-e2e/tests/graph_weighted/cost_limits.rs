//! Integer searches stop at a path that already costs too much (#2063). The result is
//! compared with the independent oracle, and NUMERIC weights keep the full search.

use crate::graph_oracle::model::{Direction, SCALE};
use crate::graph_weighted_world::{fast, slow, Link, OracleCall, Row, Variant, VariantGuard, Wg};

fn indexed(vertices: i64, links: &[Link]) -> Wg {
    let _guard = VariantGuard::set(Variant {
        exact: false,
        endpoint_indexes: true,
    });
    Wg::new(vertices, links)
}

/// The rows of a call from vertex 1 to vertex 2 and the neighborhoods its search read.
fn search(world: &Wg, rest: &str) -> (Vec<Row>, u64) {
    let read = || {
        world.fixture.cassie.metrics()["read_paths"]["graph_neighborhoods_expanded"]
            .as_u64()
            .expect("expansion counter")
    };
    let before = read();
    let rows = world.call(1, 2, rest).expect("a valid call");
    (rows, read() - before)
}

/// A link 1 -> 2 of cost 1, and a detour 1 -> 3 -> 4 -> 2 whose first link costs `first`.
fn detour(first: i64) -> Wg {
    indexed(
        4,
        &[
            slow(1, 1, 2, 1),
            slow(2, 1, 3, first),
            slow(3, 3, 4, 0),
            slow(4, 4, 2, 0),
        ],
    )
}

#[test]
fn should_not_read_the_edges_behind_one_that_exceeds_max_cost() {
    // Arrange
    let world = detour(5);

    // Act
    let (rows, neighborhoods) = search(&world, "'weight', 8, 'out', ARRAY['slow'], 4, 3");

    // Assert
    assert_eq!(rows.len(), 1);
    assert_eq!(neighborhoods, 1);
}

#[test]
fn should_read_on_from_a_path_that_costs_exactly_max_cost() {
    // Arrange
    let world = detour(4);

    // Act
    let (rows, neighborhoods) = search(&world, "'weight', 8, 'out', ARRAY['slow'], 4, 3");

    // Assert
    assert_eq!(
        rows.iter().map(|row| row.cost).collect::<Vec<_>>(),
        [SCALE, 4 * SCALE]
    );
    assert_eq!(neighborhoods, 3);
}

#[test]
fn should_not_read_the_edges_behind_one_that_exceeds_the_best_paths() {
    // Arrange
    let world = detour(5);

    // Act
    let (rows, neighborhoods) = search(&world, "'weight', 8, 'out', ARRAY['slow']");

    // Assert
    assert_eq!(rows.len(), 1);
    assert_eq!(neighborhoods, 1);
}

#[test]
fn should_agree_with_the_oracle_for_integer_weights_under_every_limit() {
    // Arrange
    let mut state = 7_u64;
    let mut below = |limit: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        i64::try_from((state >> 33) % limit).expect("small number")
    };
    let worlds = [(); 4].map(|()| {
        let links = (1..=11)
            .map(|id| slow(id, below(5) + 1, below(5) + 1, below(3)))
            .collect::<Vec<_>>();
        indexed(5, &links)
    });
    let directions = [
        (Direction::Forward, "out"),
        (Direction::Backward, "in"),
        (Direction::Undirected, "both"),
    ];
    let mut mismatches = Vec::new();

    // Act
    for (seed, world) in worlds.iter().enumerate() {
        for (from, to) in [(1, 2), (3, 5), (4, 4)] {
            for (direction, name) in directions {
                for k in [1_u32, 2, 5] {
                    for max_cost in [None, Some(0_i128), Some(2), Some(3)] {
                        let limit = max_cost.map_or("NULL".to_owned(), |cost| cost.to_string());
                        let rest = format!("'weight', 4, '{name}', ARRAY['slow'], {limit}, {k}");
                        let expected = world.oracle(from, to, |_, _| OracleCall {
                            direction,
                            labels: Some(vec!["slow".to_owned()]),
                            max_cost: max_cost.map(|cost| cost * SCALE),
                            ..OracleCall::new(4, k)
                        });
                        if world.call(from, to, &rest) != expected {
                            mismatches.push((seed, from, to, rest));
                        }
                    }
                }
            }
        }
    }

    // Assert
    assert_eq!(mismatches, Vec::new());
}

#[test]
fn should_report_a_numeric_overflow_behind_a_path_over_max_cost() {
    // Arrange
    let world = indexed(4, &[fast(1, 1, 2, 1), fast(2, 1, 3, 1), fast(3, 3, 4, 1)]);
    world.run("UPDATE fast SET weight = 9 * (10::numeric ^ 131071) WHERE id > 1");

    // Act
    let outcome = world.call(1, 2, "'weight', 3, 'out', ARRAY['fast'], 4");

    // Assert
    assert_eq!(outcome.err().as_deref(), Some("22003"));
}
