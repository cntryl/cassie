//! Indexes of the previous release with an expression or a condition whose
//! value this release computes otherwise: the text of `concat` and `||`, and
//! the elements that `@>`, `<@` and `&&` find equal.

use super::upgrade::{Database, Server};
use serde_json::{json, Value as Json};

const DUPLICATE: &str = "23505";
/// The refusal of a write to a table whose unique index has no usable keys.
const NOT_REBUILT: &str = "55000";
/// The version of an evaluated index that the previous release stored.
const PREVIOUS: u64 = 2;

/// The expressions and the condition that `CREATE INDEX` stores for
/// `definition` over `table`, which has no rows yet.
fn stored_definition(server: &Server, table: &str, definition: &str) -> Json {
    server.rows(&format!("CREATE INDEX probe ON {table} {definition}"));
    let (_, stored) = server.definition("probe");
    server.rows("DROP INDEX probe");
    stored
}

/// Leaves `index` as the previous release stored an index of `definition`: its
/// keys are those that it has now, over an expression that spells out what that
/// release computed.
fn make_previous(server: &Server, index: &str, definition: &Json) {
    server.make_definition_old(index, |stored| {
        stored["expressions"] = definition["expressions"].clone();
        stored["predicate"] = definition["predicate"].clone();
        stored["definition_semantics_version"] = json!(PREVIOUS);
    });
}

fn version(server: &Server, index: &str) -> Json {
    server.definition(index).1["definition_semantics_version"].clone()
}

#[test]
fn should_rebuild_an_old_index_of_a_value_that_is_computed_otherwise() {
    // Arrange
    let database = Database::new("evaluated-index-revised-values");
    let old = database.start();
    old.rows("CREATE TABLE p (id INT, b BOOLEAN, f FLOAT, s TEXT, na NUMERIC[])");
    let concatenated = stored_definition(&old, "p", "((concat(b)))");
    let joined = stored_definition(&old, "p", "(('v' || f))");
    let contained = stored_definition(&old, "p", "(id) WHERE na @> '{1.0}'::numeric[]");
    old.rows(
        "INSERT INTO p VALUES \
         (1, true, 1e20, '100000000000000000000', ARRAY[1.00]::numeric[]), \
         (2, false, 1.5, '1.5', ARRAY[1.0]::numeric[]), \
         (3, NULL, NULL, NULL, ARRAY[2]::numeric[])",
    );
    old.rows("CREATE INDEX p_concat ON p ((concat(b::text)))");
    old.rows("CREATE INDEX p_join ON p (('v' || s))");
    old.rows("CREATE INDEX p_contain ON p (id) WHERE na::text = '{1.0}'");
    make_previous(&old, "p_concat", &concatenated);
    make_previous(&old, "p_join", &joined);
    make_previous(&old, "p_contain", &contained);
    let before = old.entries("p");
    drop(old);

    // Act
    let server = database.start();
    let rebuilt = server.entries("p");
    let found = [
        "SELECT id FROM p WHERE concat(b) = 't'",
        "SELECT id FROM p WHERE 'v' || f = 'v100000000000000000000'",
        "SELECT id FROM p WHERE na @> '{1.0}'::numeric[] ORDER BY id",
    ]
    .map(|sql| server.ids(sql));
    let versions = ["p_concat", "p_join", "p_contain"].map(|index| version(&server, index));
    drop(server);
    let again = database.start().entries("p");

    // Assert
    assert_eq!(found, [vec![1], vec![1], vec![1, 2]]);
    assert_eq!(versions, [json!(3), json!(3), json!(3)]);
    assert!(before.iter().all(|key| !rebuilt.contains(key)));
    assert_eq!(rebuilt.len(), before.len() + 1, "row 1 joins the condition");
    assert_eq!(again, rebuilt);
}

#[test]
fn should_enforce_an_old_unique_index_on_the_values_that_are_computed_now() {
    // Arrange
    let database = Database::new("evaluated-index-revised-unique");
    let old = database.start();
    old.rows("CREATE TABLE q (id INT, a TEXT, b BOOLEAN)");
    let concatenated = stored_definition(&old, "q", "((concat(a, b)))");
    old.rows("INSERT INTO q VALUES (1, 'x', true), (2, 'y', false)");
    old.rows("CREATE UNIQUE INDEX q_u ON q ((concat(a, b::text)))");
    make_previous(&old, "q_u", &concatenated);
    drop(old);

    // Act
    let server = database.start();
    let valid = server.is_valid("q_u");
    let found = server.ids("SELECT id FROM q WHERE concat(a, b) = 'xt'");
    let outcomes = [
        "INSERT INTO q VALUES (3, 'x', true)",
        "INSERT INTO q VALUES (4, 'xt', NULL)",
        "INSERT INTO q VALUES (5, 'z', true)",
    ]
    .map(|sql| server.outcome(sql));

    // Assert
    assert!(valid);
    assert_eq!(found, [1]);
    assert_eq!(outcomes, [DUPLICATE, DUPLICATE, "ok"]);
}

#[test]
fn should_refuse_writes_while_an_old_unique_index_holds_one_value_twice() {
    // Arrange
    let database = Database::new("evaluated-index-revised-duplicates");
    let old = database.start();
    old.rows("CREATE TABLE q (id INT, a TEXT, b BOOLEAN)");
    let concatenated = stored_definition(&old, "q", "((concat(a, b)))");
    old.rows("INSERT INTO q VALUES (1, '', true), (2, 't', NULL)");
    old.rows("CREATE UNIQUE INDEX q_u ON q ((concat(a, b::text)))");
    make_previous(&old, "q_u", &concatenated);
    drop(old);

    // Act
    let server = database.start();
    let valid = server.is_valid("q_u");
    let found = server.ids("SELECT id FROM q WHERE concat(a, b) = 't' ORDER BY id");
    let refused = server.outcome("INSERT INTO q VALUES (3, 'x', true)");
    let removed = server.outcome("DELETE FROM q WHERE id = 2");
    let rebuilt = server.outcome("REINDEX INDEX q_u");
    let valid_afterwards = server.is_valid("q_u");
    let duplicate = server.outcome("INSERT INTO q VALUES (4, '', true)");
    let distinct = server.outcome("INSERT INTO q VALUES (5, 'x', true)");

    // Assert
    assert!(!valid);
    assert_eq!(found, [1, 2]);
    assert_eq!([refused, removed, rebuilt], [NOT_REBUILT, "ok", "ok"]);
    assert!(valid_afterwards);
    assert_eq!([duplicate, distinct], [DUPLICATE, "ok"]);
}

#[test]
fn should_start_without_reading_rows_for_old_indexes_of_unchanged_values() {
    // Arrange
    let database = Database::new("evaluated-index-revised-unaffected");
    let old = database.start();
    old.rows("CREATE TABLE u (id INT, a TEXT, b BOOLEAN, doc JSONB)");
    old.rows("INSERT INTO u VALUES (1, 'A', true, '{\"k\":1}'), (2, 'B', false, '{\"k\":2}')");
    old.rows("CREATE UNIQUE INDEX u_lower ON u ((lower(a)))");
    old.rows("CREATE INDEX u_flag ON u (id) WHERE b");
    old.rows("CREATE INDEX u_doc ON u (id) WHERE doc @> '{\"k\":1}'::jsonb");
    old.rows("CREATE INDEX u_next ON u ((id + 1))");
    let names = ["u_lower", "u_flag", "u_doc", "u_next"];
    for name in names {
        old.make_definition_old(name, |stored| {
            stored["definition_semantics_version"] = json!(PREVIOUS);
        });
    }
    let before = old.entries("u");
    old.break_rows();
    drop(old);

    // Act
    let server = database.start();
    let valid = names.map(|name| server.is_valid(name));
    let versions = names.map(|name| version(&server, name));
    let after = server.entries("u");

    // Assert
    assert_eq!(valid, [true; 4]);
    let previous = [(); 4].map(|()| json!(PREVIOUS));
    assert_eq!(versions, previous);
    assert_eq!(after, before);
}
