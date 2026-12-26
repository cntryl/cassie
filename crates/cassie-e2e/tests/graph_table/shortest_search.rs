//! Shortest selectors against the independent oracle on pseudo-random graphs, and the work
//! and memory of their level-by-level search (#2062). Every comparison covers the complete
//! chosen path and the result order. Shapes that keep the full search are compared too.

use crate::graph_oracle::model::{Direction, Edge, Path, Scalar, Vertex};
use crate::graph_oracle::pattern::{
    EdgePattern, Mode, Pattern, Quantifier, Selector, VertexPattern,
};
use crate::graph_oracle::select::{candidates, select};
use crate::graph_table_paths::{oracle_shape, project, shape};
use crate::graph_table_resources::{failure, limited};
use crate::graph_table_world::{link, node, Link, Variant, VariantGuard, World};

const DIRECTIONS: [(Direction, &str, &str); 3] = [
    (Direction::Forward, "-", "->"),
    (Direction::Backward, "<-", "-"),
    (Direction::Undirected, "-", "-"),
];
const SEEDS: [u64; 4] = [3, 17, 40, 91];

/// Ten links among five nodes, with parallel links, self-loops and inactive links.
fn random_world(seed: u64) -> World {
    let mut state = seed;
    let mut below = |limit: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        i64::try_from((state >> 33) % limit).expect("small number")
    };
    let links = (1..=10)
        .map(|num| Link {
            active: below(5) > 0,
            ..link(num, below(5) + 1, below(5) + 1)
        })
        .collect::<Vec<_>>();
    World::simple(&(1..=5).map(node).collect::<Vec<_>>(), &links)
}

fn selectors(mode: &str) -> [(Selector, String); 3] {
    [
        (
            Selector::AnyShortest,
            format!("KEEP ANY SHORTEST {mode} PATH"),
        ),
        (
            Selector::Shortest(1),
            format!("KEEP SHORTEST 1 {mode} PATHS"),
        ),
        (
            Selector::Shortest(3),
            format!("KEEP SHORTEST 3 {mode} PATHS"),
        ),
    ]
}

fn any() -> VertexPattern {
    VertexPattern::labeled(&["node"])
}

fn score_above(least: i64) -> VertexPattern {
    any().when(move |vertex: &Vertex| {
        matches!(vertex.props.get("score"), Some(Scalar::Int(score)) if *score > least)
    })
}

fn hop(direction: Direction, quantifier: Quantifier) -> EdgePattern {
    EdgePattern::new(direction)
        .labeled(&["link"])
        .quantified(quantifier)
}

fn is_active(edge: &Edge) -> bool {
    edge.props.get("active") == Some(&Scalar::Bool(true))
}

/// The statement's paths and the oracle's, both in result order. `keep` states what the
/// oracle's patterns cannot: conditions between the elements of one path, before selection.
fn differs(world: &World, sql: &str, pattern: &Pattern, keep: fn(&Path) -> bool) -> bool {
    let actual = project(world, sql).iter().map(shape).collect::<Vec<_>>();
    let mut matching = candidates(&world.graph, pattern).expect("a valid pattern");
    matching.retain(keep);
    let expected = select(matching, pattern.selector)
        .iter()
        .map(|path| oracle_shape(world, path))
        .collect::<Vec<_>>();
    actual != expected
}

#[test]
pub(crate) fn should_choose_the_oracle_paths_for_one_quantified_edge() {
    // Arrange
    let bounded = [
        (Quantifier::one(), ""),
        (Quantifier::between(0, 3), "{0,3}"),
        (Quantifier::between(1, 3), "{1,3}"),
        (Quantifier::between(2, 3), "{2,3}"),
    ];
    let unbounded = [(Quantifier::star(), "*"), (Quantifier::plus(), "+")];
    let modes = [
        (Mode::Walk, "WALK", &bounded[..]),
        (Mode::Trail, "TRAIL", &bounded[..]),
        (Mode::Acyclic, "ACYCLIC", &bounded[..]),
        (Mode::Simple, "SIMPLE", &bounded[..]),
        (Mode::Trail, "TRAIL", &unbounded[..]),
        (Mode::Acyclic, "ACYCLIC", &unbounded[..]),
        (Mode::Simple, "SIMPLE", &unbounded[..]),
    ];
    let mut mismatches = Vec::new();

    // Act
    for seed in SEEDS {
        let world = random_world(seed);
        for (mode, mode_text, bounds) in modes {
            for (direction, before, after) in DIRECTIONS {
                for (quantifier, bound) in bounds {
                    for (selector, keep) in selectors(mode_text) {
                        let pattern = Pattern::new(any())
                            .step(hop(direction, *quantifier).when(is_active), score_above(1))
                            .mode(mode)
                            .select(selector);
                        let sql = format!(
                            "p = (s IS node) {before}[e IS link WHERE e.active]{after}{bound} \
                             (t IS node WHERE t.score > 1) {keep}"
                        );
                        if differs(&world, &sql, &pattern, |_| true) {
                            mismatches.push((seed, sql));
                        }
                    }
                }
            }
        }
    }

    // Assert
    assert_eq!(mismatches, Vec::new());
}

/// A pattern of the statement and of the oracle, with what the oracle's cannot state.
struct Chain {
    text: String,
    pattern: Pattern,
    keep: fn(&Path) -> bool,
}

/// Patterns of several edges, and patterns whose elements depend on each other.
fn chains(direction: Direction, before: &str, after: &str) -> [Chain; 6] {
    let edge = |min, max| hop(direction, Quantifier::between(min, max));
    let to = |bound: &str| format!("{before}[IS link]{after}{bound}");
    let one = to("");
    [
        Chain {
            text: format!(
                "(s IS node) {one} (m IS node WHERE m.score > 1) {} (t)",
                to("{0,2}")
            ),
            pattern: Pattern::new(any())
                .step(edge(1, 1), score_above(1))
                .step(edge(0, 2), any()),
            keep: |_| true,
        },
        Chain {
            text: format!(
                "(s IS node) {} (m IS node WHERE m.score > 2) {one} (t)",
                to("{1,3}")
            ),
            pattern: Pattern::new(any())
                .step(edge(1, 3), score_above(2))
                .step(edge(1, 1), any()),
            keep: |_| true,
        },
        Chain {
            text: format!("(s IS node) {} (IS node) {} (t)", to("{0,2}"), to("{1,2}")),
            pattern: Pattern::new(any())
                .step(edge(0, 2), any())
                .step(edge(1, 2), any()),
            keep: |_| true,
        },
        Chain {
            text: format!("(s IS node) {} (s IS node)", to("{1,3}")),
            pattern: Pattern::new(any()).step(edge(1, 3), any()),
            keep: |path| path.start() == path.end(),
        },
        Chain {
            text: format!("(s IS node) {one} (m IS node) {} (m IS node)", to("{1,2}")),
            pattern: Pattern::new(any())
                .step(edge(1, 1), any())
                .step(edge(1, 2), any()),
            keep: |path| &path.vertices[1] == path.end(),
        },
        Chain {
            text: format!(
                "(s IS node) {} (t IS node WHERE t.score <> s.score)",
                to("{0,3}")
            ),
            pattern: Pattern::new(any()).step(edge(0, 3), any()),
            keep: |path| path.start() != path.end(),
        },
    ]
}

#[test]
pub(crate) fn should_choose_the_oracle_paths_for_edge_chains_with_repeated_variables() {
    // Arrange
    let modes = [
        (Mode::Walk, "WALK"),
        (Mode::Trail, "TRAIL"),
        (Mode::Acyclic, "ACYCLIC"),
        (Mode::Simple, "SIMPLE"),
    ];
    let mut mismatches = Vec::new();

    // Act
    for seed in SEEDS {
        let world = random_world(seed);
        for (mode, mode_text) in modes {
            for (direction, before, after) in DIRECTIONS {
                for (selector, selector_text) in selectors(mode_text) {
                    for chain in chains(direction, before, after) {
                        let pattern = chain.pattern.mode(mode).select(selector);
                        let sql = format!("p = {} {selector_text}", chain.text);
                        if differs(&world, &sql, &pattern, chain.keep) {
                            mismatches.push((seed, sql));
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
fn should_bind_the_vertex_between_two_edges_to_its_place_on_the_path() {
    // Arrange: one path 1 → 2 → 3 → 4 → 5, so the ends decide every vertex between them.
    let links = (1..=4).map(|num| link(num, num, num + 1));
    let world = World::simple(
        &(1..=5).map(node).collect::<Vec<_>>(),
        &links.collect::<Vec<_>>(),
    );
    let long = "-[IS link]->{1,3}";
    let patterns = [
        format!("(s IS node) {long} (m IS node) -[IS link]-> (t IS node)"),
        format!("(s IS node) -[IS link]-> (n IS node) {long} (m IS node) -[IS link]-> (t IS node)"),
        format!(
            "(s IS node) {long} (m IS node) <-[IS link]-{{0}} (n IS node) -[IS link]-> (t IS node)"
        ),
    ];
    let expected = [
        vec![
            (1, 2, 3),
            (1, 3, 4),
            (1, 4, 5),
            (2, 3, 4),
            (2, 4, 5),
            (3, 4, 5),
        ],
        vec![(1, 3, 4), (1, 4, 5), (2, 4, 5)],
        vec![
            (1, 2, 3),
            (1, 3, 4),
            (1, 4, 5),
            (2, 3, 4),
            (2, 4, 5),
            (3, 4, 5),
        ],
    ];

    for (pattern, expected) in patterns.iter().zip(expected) {
        // Act
        let mut bound = world
            .query(
                &format!("{pattern} KEEP ANY SHORTEST PATH"),
                "s.num AS s, m.num AS m, t.num AS t",
            )
            .iter()
            .map(|row| (row[0], row[1], row[2]))
            .collect::<Vec<_>>();
        bound.sort_unstable();

        // Assert
        assert_eq!(bound, expected, "{pattern}");
    }
}

/// Node 1 followed by three layers of `width` nodes, each linked to the whole next layer.
fn layered(width: i64) -> (World, u64) {
    let _guard = VariantGuard::set(Variant {
        exact: false,
        endpoint_indexes: true,
    });
    let at = |layer: i64, place: i64| 2 + layer * width + place;
    let mut links = Vec::new();
    let mut connect = |from, to| {
        let num = i64::try_from(links.len()).expect("few links") + 1;
        links.push(link(num, from, to));
    };
    for to in 0..width {
        connect(1, at(0, to));
        for layer in 0..2 {
            for from in 0..width {
                connect(at(layer, from), at(layer + 1, to));
            }
        }
    }
    let nodes = (1..=1 + 3 * width).map(node).collect::<Vec<_>>();
    let edges = links.len() as u64;
    (World::simple(&nodes, &links), edges)
}

/// The rows of a shortest search from node 1, and the edges it followed. The second pattern
/// adds no edges: the counters are kept for joined patterns.
fn followed(world: &World, selector: &str) -> (usize, u64) {
    let rows = world.query(
        &format!(
            "(a IS node WHERE a.num = 1) -[IS link]->{{1,3}} (b IS node), (a IS node) {selector}"
        ),
        "b.num AS b",
    );
    let metrics = world.fixture.cassie.metrics();
    let followed = metrics["read_paths"]["graph_last_branch_expansions"][0]
        .as_u64()
        .expect("edges of the first pattern");
    (rows.len(), followed)
}

#[test]
fn should_follow_each_edge_once_for_any_shortest_path() {
    // Arrange
    let worlds = [2, 3, 5].map(layered);

    for (world, edges) in &worlds {
        // Act
        let (rows, followed) = followed(world, "KEEP ANY SHORTEST PATH");

        // Assert
        assert_eq!(rows, world.graph.vertices.len() - 1);
        assert_eq!(followed, *edges);
    }
}

#[test]
fn should_follow_an_edge_again_for_each_hop_below_the_lower_bound() {
    // Arrange: 1 → 2 → 1. A path of at least three hops goes around.
    let world = World::simple(&[node(1), node(2)], &[link(1, 1, 2), link(2, 2, 1)]);
    let search = |bounds: &str| {
        let rows = world.query(
            &format!(
                "(a IS node WHERE a.num = 1) -[IS link]->{bounds} (b IS node), (a IS node) \
                 KEEP ANY SHORTEST PATH"
            ),
            "b.num AS b",
        );
        let metrics = world.fixture.cassie.metrics();
        let followed = metrics["read_paths"]["graph_last_branch_expansions"][0].as_u64();
        (rows.len(), followed)
    };

    // Act
    let counts = ["{0,9}", "{1,9}", "{3,9}"].map(search);

    // Assert: one edge for each hop below the lower bound, and then both.
    assert_eq!(counts, [(2, Some(2)), (2, Some(3)), (2, Some(5))]);
}

#[test]
fn should_follow_each_edge_at_most_k_times_for_shortest_k_paths() {
    // Arrange
    let worlds = [3, 5].map(layered);

    for (world, edges) in &worlds {
        // Act
        let (rows, followed) = followed(world, "KEEP SHORTEST 2 PATHS");

        // Assert: the first layer has one path to each node and the others have two.
        let width = (world.graph.vertices.len() - 1) / 3;
        assert_eq!(rows, 5 * width);
        assert!(followed <= 2 * edges, "{followed} of {edges} edges");
    }
}

#[test]
fn should_find_shortest_paths_in_a_budget_too_small_for_every_path() {
    // Arrange
    let world = limited(6, 1024 * 1024);
    let pattern = "(s IS node) -[IS link]->{1,7} (t IS node)";
    let all = format!("SELECT * FROM GRAPH_TABLE (g MATCH {pattern} COLUMNS (s.num AS s)) AS t");

    // Act
    let refused = failure(&world, &all);
    let rows = world.query(
        &format!("{pattern} KEEP ANY SHORTEST PATH"),
        "s.num AS s, t.num AS t",
    );

    // Assert
    assert_eq!(refused.sql_state(), "54000");
    assert_eq!(rows.len(), 36);
}
