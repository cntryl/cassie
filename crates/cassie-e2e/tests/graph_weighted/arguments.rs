//! Argument validation of `graph_weighted_paths`, with the contract's SQLSTATEs.

use crate::graph_weighted_world::{fast, fast_edge, started, vertex, Wg};
use cassie::types::Value;

fn world() -> Wg {
    Wg::new(
        3,
        &[
            crate::graph_weighted_world::fast(1, 1, 2, 1),
            crate::graph_weighted_world::slow(2, 2, 3, 2),
        ],
    )
}

/// SQLSTATE of the call `'wg', source 1, target 2, <rest>`.
fn state(world: &Wg, rest: &str) -> String {
    match world.call(1, 2, rest) {
        Ok(_) => "success".to_owned(),
        Err(state) => state,
    }
}

fn state_of_arguments(world: &Wg, arguments: &str) -> String {
    match world.call_with(arguments) {
        Ok(_) => "success".to_owned(),
        Err(state) => state,
    }
}

#[test]
fn should_reject_a_null_required_argument_with_22004() {
    // Arrange
    let world = world();
    let (one, two) = (vertex(1), vertex(2));
    let calls = [
        format!("NULL, {one}, {two}, 'weight', 1"),
        format!("'wg', NULL, {two}, 'weight', 1"),
        format!("'wg', {one}, NULL, 'weight', 1"),
        format!("'wg', {one}, {two}, NULL, 1"),
        format!("'wg', {one}, {two}, 'weight', NULL"),
    ];

    // Act
    let states = calls
        .iter()
        .map(|call| state_of_arguments(&world, call))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(states, vec!["22004"; 5]);
}

#[test]
fn should_reject_an_explicit_null_direction_or_k_with_22004() {
    // Arrange
    let world = world();

    // Act
    let direction = state(&world, "'weight', 1, NULL");
    let k = state(&world, "'weight', 1, 'out', NULL, NULL, NULL");

    // Assert
    assert_eq!((direction.as_str(), k.as_str()), ("22004", "22004"));
}

#[test]
fn should_reject_a_null_element_in_the_label_array_with_22004() {
    // Arrange
    let world = world();

    // Act
    let result = state(&world, "'weight', 1, 'out', ARRAY['fast', NULL]");

    // Assert
    assert_eq!(result, "22004");
}

#[test]
fn should_reject_invalid_bounds_or_direction_with_22023() {
    // Arrange
    let world = world();
    let calls = [
        "'weight', -1",
        "'weight', 1, 'sideways'",
        "'weight', 1, 'OUT'",
        "'weight', 1, 'out', NULL, NULL, 0",
        "'weight', 1, 'out', NULL, NULL, -3",
        "'weight', 1, 'out', NULL, -0.5",
        "'weight', 1, 'out', NULL, 'NaN'::numeric",
    ];

    // Act
    let states = calls
        .iter()
        .map(|rest| state(&world, rest))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(states, vec!["22023"; calls.len()]);
}

#[test]
fn should_reject_an_edge_reference_as_source_or_target_with_22023() {
    // Arrange
    let world = world();
    let edge = fast_edge(1);
    let calls = [
        format!("'wg', {edge}, {}, 'weight', 1", vertex(2)),
        format!("'wg', {}, {edge}, 'weight', 1", vertex(1)),
    ];

    // Act
    let states = calls
        .iter()
        .map(|call| state_of_arguments(&world, call))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(states, vec!["22023"; 2]);
}

#[test]
fn should_reject_an_unknown_graph_or_label_with_42704() {
    // Arrange
    let world = world();
    let (one, two) = (vertex(1), vertex(2));

    // Act
    let graph = state_of_arguments(&world, &format!("'missing', {one}, {two}, 'weight', 1"));
    let label = state(&world, "'weight', 1, 'out', ARRAY['nope']");

    // Assert
    assert_eq!((graph.as_str(), label.as_str()), ("42704", "42704"));
}

#[test]
fn should_reject_a_reference_to_another_graph_with_42704() {
    // Arrange
    let world = world();
    let other = "cassie_graph.vertex_ref('other', 'n', ARRAY[cassie_graph.key_part(1::bigint)])";

    // Act
    let result = state_of_arguments(
        &world,
        &format!("'wg', {other}, {}, 'weight', 1", vertex(2)),
    );

    // Assert
    assert_eq!(result, "42704");
}

#[test]
fn should_reject_a_reference_to_a_missing_vertex_with_42704() {
    // Arrange
    let world = world();

    let one = vertex(1);
    let ghost = format!(
        "ROW(({one}).database_id, ({one}).graph_id, ({one}).mapping_id, 1::smallint, \
         ARRAY[cassie_graph.key_part(99::bigint)])::cassie_graph.graph_element_ref"
    );

    // Act
    let result = state_of_arguments(&world, &format!("'wg', {one}, {ghost}, 'weight', 1"));

    // Assert
    assert_eq!(result, "42704");
}

#[test]
fn should_reject_an_unknown_weight_property_with_42703() {
    // Arrange
    let world = world();

    // Act
    let unknown = state(&world, "'nothing', 1");
    let missing_on_one_mapping = state(&world, "'extra', 1");

    // Assert
    assert_eq!(
        (unknown.as_str(), missing_on_one_mapping.as_str()),
        ("42703", "42703")
    );
}

#[test]
fn should_accept_a_property_that_only_the_selected_mappings_carry() {
    // Arrange
    let world = world();

    // Act
    let restricted = world.call(2, 3, "'extra', 1, 'out', ARRAY['slow']");

    // Assert
    assert_eq!(restricted.expect("call succeeds").len(), 1);
}

#[test]
fn should_reject_incompatible_declared_weight_types_with_42804() {
    // Arrange
    let world = world();

    // Act
    let text = state(&world, "'note', 1, 'out', ARRAY['fast']");
    let float = state(&world, "'ratio', 1, 'out', ARRAY['fast']");

    // Assert
    assert_eq!((text.as_str(), float.as_str()), ("42804", "42804"));
}

#[test]
fn should_reject_wrongly_typed_arguments_with_42804() {
    // Arrange
    let world = world();
    let (one, two) = (vertex(1), vertex(2));
    let calls = [
        format!("'wg', 1, {two}, 'weight', 1"),
        format!("'wg', {one}, {two}, 'weight', 'many'"),
        format!("'wg', {one}, {two}, 'weight', 1, 'out', 'fast'"),
    ];

    // Act
    let states = calls
        .iter()
        .map(|call| state_of_arguments(&world, call))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(states, vec!["42804"; 3]);
}

fn cost_world() -> Wg {
    Wg::new(3, &[fast(1, 1, 2, 2), fast(2, 2, 3, 3), fast(3, 1, 3, 6)])
}

fn with_max_cost(world: &Wg, limit: &str) -> Result<usize, String> {
    world
        .call(1, 3, &format!("'weight', 2, 'out', NULL, {limit}, 5"))
        .map(|rows| rows.len())
}

#[test]
fn should_accept_a_numeric_literal_max_cost_inclusively() {
    // Arrange
    let world = cost_world();

    // Act
    let at = with_max_cost(&world, "5.0");
    let below = with_max_cost(&world, "4.999999");

    // Assert
    assert_eq!((at, below), (Ok(1), Ok(0)));
}

#[test]
fn should_convert_a_float_max_cost_through_numeric() {
    // Arrange
    let world = cost_world();

    // Act
    let exact = with_max_cost(&world, "5::double precision");
    let fractional = with_max_cost(&world, "5.5::double precision");
    let real = with_max_cost(&world, "5.5::real");

    // Assert
    assert_eq!((exact, fractional, real), (Ok(1), Ok(1), Ok(1)));
}

#[test]
fn should_reject_a_non_finite_or_negative_max_cost_with_22023() {
    // Arrange
    let world = cost_world();

    // Act
    let states = [
        with_max_cost(&world, "'NaN'::double precision"),
        with_max_cost(&world, "'Infinity'::double precision"),
        with_max_cost(&world, "-1.5::double precision"),
        with_max_cost(&world, "-1"),
    ];

    // Assert
    assert_eq!(
        states,
        ["22023", "22023", "22023", "22023"].map(|state| Err(state.to_owned()))
    );
}

#[test]
fn should_apply_the_float_to_numeric_digit_rule_to_a_float_max_cost() {
    // Arrange
    let world = Wg::new(
        2,
        &[crate::graph_weighted_world::fast_micro(1, 1, 2, 100_000)],
    );
    let call = |limit: &str| {
        world
            .call(1, 2, &format!("'weight', 1, 'out', NULL, {limit}, 1"))
            .map(|rows| rows.len())
    };

    // Act
    let double = call("0.1::double precision");
    let real = call("0.1::real");
    let below = call("0.09999::double precision");

    // Assert
    assert_eq!((double, real, below), (Ok(1), Ok(1), Ok(0)));
}

/// The costs of every road from 1 to 2, or the SQLSTATE of the call. The `"Road"` edge has
/// `"Cost"` 10 and `cost` 1; the `road` edge has `"Cost"` 50 and `cost` 5.
fn road_costs(property: &str, label: &str) -> Result<Vec<Value>, String> {
    let edge = |table: &str, label: &str| {
        format!(
            "{table} AS {table} KEY (id) SOURCE KEY (a) REFERENCES n (id) \
             DESTINATION KEY (b) REFERENCES n (id) LABEL {label} PROPERTIES (\"Cost\", cost)"
        )
    };
    let graph = format!(
        "CREATE PROPERTY GRAPH roads VERTEX TABLES (v AS n KEY (id) LABEL node PROPERTIES (id)) \
         EDGE TABLES ({}, {})",
        edge("upper_roads", "\"Road\""),
        edge("lower_roads", "road")
    );
    let columns = "(id BIGINT PRIMARY KEY, a BIGINT NOT NULL, b BIGINT NOT NULL, \"Cost\" INT, \
                   cost INT)";
    let fixture = started(
        None,
        &[
            "CREATE TABLE v (id BIGINT PRIMARY KEY)",
            "INSERT INTO v VALUES (1), (2)",
            &format!("CREATE TABLE upper_roads {columns}"),
            &format!("CREATE TABLE lower_roads {columns}"),
            "INSERT INTO upper_roads VALUES (1, 1, 2, 10, 1)",
            "INSERT INTO lower_roads VALUES (1, 1, 2, 50, 5)",
            &graph,
        ],
    );
    let end = |id: i64| {
        format!("cassie_graph.vertex_ref('roads', 'n', ARRAY[cassie_graph.key_part({id}::bigint)])")
    };
    fixture
        .execute(&format!(
            "SELECT p.cost::text FROM graph_weighted_paths('roads', {}, {}, '{property}', 1, \
             'out', ARRAY['{label}'], NULL, 5) AS p ORDER BY p.path_rank",
            end(1),
            end(2)
        ))
        .map(|result| result.rows().iter().map(|row| row[0].clone()).collect())
        .map_err(|error| error.sql_state().to_owned())
}

/// Refs #2927.
#[test]
fn should_select_only_the_exact_label_and_weight_property() {
    // Arrange
    let cost =
        |text: &str| -> Result<Vec<Value>, String> { Ok(vec![Value::String(text.to_owned())]) };

    // Act
    let selected = [
        road_costs("cost", "road"),
        road_costs("Cost", "road"),
        road_costs("cost", "Road"),
        road_costs("Cost", "Road"),
    ];
    let unknown = [road_costs("cost", "ROAD"), road_costs("COST", "road")];

    // Assert
    assert_eq!(selected, [cost("5"), cost("50"), cost("1"), cost("10")]);
    assert_eq!(unknown, [Err("42704".to_owned()), Err("42703".to_owned())]);
}

/// Refs #2927.
#[test]
fn should_select_unquoted_names_by_their_folded_spelling() {
    // Arrange
    let fixture = started(
        None,
        &[
            "CREATE TABLE V (Id BIGINT PRIMARY KEY)",
            "INSERT INTO V VALUES (1), (2)",
            "CREATE TABLE E (Id BIGINT PRIMARY KEY, A BIGINT NOT NULL, B BIGINT NOT NULL, Km INT)",
            "INSERT INTO E VALUES (1, 1, 2, 7)",
            "CREATE PROPERTY GRAPH Roads VERTEX TABLES (V AS N KEY (Id) LABEL Node PROPERTIES (Id)) \
             EDGE TABLES (E AS L KEY (Id) SOURCE KEY (A) REFERENCES N (Id) \
             DESTINATION KEY (B) REFERENCES N (Id) LABEL Road PROPERTIES (Km))",
        ],
    );
    let end = |id: i64| {
        format!("cassie_graph.vertex_ref('roads', 'n', ARRAY[cassie_graph.key_part({id}::bigint)])")
    };

    // Act
    let costs = fixture.rows(&format!(
        "SELECT p.cost::text FROM graph_weighted_paths('roads', {}, {}, 'km', 1, 'out', \
         ARRAY['road']) AS p",
        end(1),
        end(2)
    ));

    // Assert
    assert_eq!(costs, vec![vec![Value::String("7".to_owned())]]);
}
