//! A replayed row passes the checks an `INSERT` of it makes (#2031).

use cassie::app::{Cassie, CassieSession, ProjectionReplayBatch, ProjectionReplayEvent};
use cassie::types::Value;
use cassie_runtime::CassieError;

use super::support_sql::{canonical_test_collection, new_in_memory_cassie};

const SOURCE: &str = "orders-stream";

fn with_orders(test: impl FnOnce(&Cassie, &CassieSession)) {
    with_tables(
        &[
            "CREATE TABLE customers (id INT PRIMARY KEY)",
            "INSERT INTO customers VALUES (1)",
            "CREATE TABLE orders (id INT PRIMARY KEY, qty INT NOT NULL CHECK (qty > 0), \
             customer INT, status TEXT NOT NULL DEFAULT 'new', note TEXT, \
             FOREIGN KEY (customer) REFERENCES customers (id))",
        ],
        test,
    );
}

fn with_tables(statements: &[&str], test: impl FnOnce(&Cassie, &CassieSession)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for statement in statements {
            cassie
                .execute_sql(&session, statement, vec![])
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        test(&cassie, &session);
    });
}

/// An event that stores `payload` as `document`, or deletes it.
fn event(id: &str, document: &str, payload: Option<serde_json::Value>) -> ProjectionReplayEvent {
    ProjectionReplayEvent {
        event_id: id.to_string(),
        checkpoint: id.to_string(),
        position: None,
        document_id: document.to_string(),
        payload,
    }
}

fn replay(
    cassie: &Cassie,
    table: &str,
    events: Vec<ProjectionReplayEvent>,
) -> Result<u64, CassieError> {
    cassie
        .replay_projection_batch(ProjectionReplayBatch {
            projection: canonical_test_collection(cassie, table),
            source_identity: SOURCE.to_string(),
            batch_id: "batch".to_string(),
            lag: 0,
            events,
        })
        .map(|report| report.applied_event_count)
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect("query")
        .rows()
        .to_vec()
}

fn message(result: Result<u64, CassieError>) -> String {
    result.expect_err("the batch is refused").to_string()
}

fn seen(cassie: &Cassie, table: &str, event: &str) -> bool {
    cassie
        .midge
        .has_projection_event(&canonical_test_collection(cassie, table), SOURCE, event)
        .expect("ledger")
}

fn last_checkpoint(cassie: &Cassie, table: &str) -> Option<String> {
    cassie
        .midge
        .projection_metadata(&canonical_test_collection(cassie, table))
        .expect("metadata")
        .expect("table metadata")
        .source_checkpoint
}

/// What a batch of one good order and then `bad` left behind.
struct Refusal {
    message: String,
    orders: Vec<Vec<Value>>,
    recorded: (bool, bool),
    checkpoint: Option<String>,
}

fn replay_after_a_good_order(bad: serde_json::Value) -> Refusal {
    let mut refusal = None;
    with_orders(|cassie, session| {
        let good = serde_json::json!({"id": 1, "qty": 2, "customer": 1});
        let result = replay(
            cassie,
            "orders",
            vec![
                event("good", "order-1", Some(good)),
                event("bad", "order-2", Some(bad)),
            ],
        );
        refusal = Some(Refusal {
            message: message(result),
            orders: rows(cassie, session, "SELECT count(*) FROM orders"),
            recorded: (
                seen(cassie, "orders", "good"),
                seen(cassie, "orders", "bad"),
            ),
            checkpoint: last_checkpoint(cassie, "orders"),
        });
    });
    refusal.expect("the batch ran")
}

/// The batch names the refused event and leaves rows, ledger and checkpoint.
fn assert_nothing_published(refusal: &Refusal, reason: &str) {
    let message = &refusal.message;
    assert!(message.contains("event 'bad'"), "{message}");
    assert!(message.contains(reason), "{message}");
    assert_eq!(refusal.orders, vec![vec![Value::Int64(0)]]);
    assert_eq!(refusal.recorded, (false, false));
    assert_eq!(refusal.checkpoint, None);
}

#[test]
fn should_refuse_a_replayed_null_in_a_not_null_column() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "qty": null, "customer": 1});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "violates not-null constraint");
}

#[test]
fn should_refuse_a_replayed_row_without_a_not_null_column() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "customer": 1});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "violates not-null constraint");
}

#[test]
fn should_refuse_a_replayed_row_that_fails_a_check() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "qty": -5, "customer": 1});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "violates check constraint");
}

#[test]
fn should_refuse_a_replayed_row_without_its_referenced_row() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "qty": 1, "customer": 999});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "violates foreign key constraint");
}

#[test]
fn should_name_the_event_that_repeats_a_primary_key() {
    // Arrange
    let bad = serde_json::json!({"id": 1, "qty": 1, "customer": 1});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "violates unique constraint");
}

#[test]
fn should_name_the_event_that_repeats_a_stored_unique_index_key() {
    // Arrange
    with_tables(
        &[
            "CREATE TABLE coupons (id INT PRIMARY KEY, code TEXT)",
            "CREATE UNIQUE INDEX coupons_code ON coupons (code)",
            "INSERT INTO coupons VALUES (1, 'spring')",
        ],
        |cassie, session| {
            let repeated = serde_json::json!({"id": 2, "code": "spring"});

            // Act
            let result = replay(
                cassie,
                "coupons",
                vec![event("bad", "coupon-2", Some(repeated))],
            );

            // Assert
            let message = message(result);
            assert!(message.contains("event 'bad'"), "{message}");
            assert!(message.contains("violates unique constraint"), "{message}");
            assert_eq!(
                rows(cassie, session, "SELECT count(*) FROM coupons"),
                vec![vec![Value::Int64(1)]]
            );
            assert!(!seen(cassie, "coupons", "bad"));
        },
    );
}

/// The payload spells arrays as nested JSON and enum members as labels, as an
/// event handler does. `INSERT` of the same values is the oracle.
#[test]
fn should_replay_the_nested_arrays_that_insert_accepts() {
    // Arrange
    with_tables(
        &[
            "CREATE TYPE color AS ENUM ('red', 'blue')",
            "CREATE TYPE grid AS (cells INT[])",
            "CREATE DOMAIN matrix AS INT[]",
            "CREATE TABLE shapes (id INT PRIMARY KEY, n INT[], c color[], m matrix, g grid)",
            "INSERT INTO shapes VALUES (1, '{{1,2},{3,4}}', '{{red},{blue}}', \
             '{{5,6},{7,8}}', '(\"{{1,2},{3,4}}\")')",
        ],
        |cassie, session| {
            let grid = rows(
                cassie,
                session,
                "SELECT oid FROM pg_catalog.pg_type WHERE typname = 'grid'",
            );
            let Value::Int64(grid) = grid[0][0] else {
                panic!("type oid: {grid:?}");
            };
            let payload = serde_json::json!({
                "id": 2,
                "n": [[1, 2], [3, 4]],
                "c": [["red"], ["blue"]],
                "m": [[5, 6], [7, 8]],
                "g": {"$cassie_record_v1": {"oid": grid, "fields": [[[1, 2], [3, 4]]]}},
            });

            // Act
            let result = replay(
                cassie,
                "shapes",
                vec![event("shape", "shape-2", Some(payload))],
            );

            // Assert
            assert_eq!(result.expect("replay"), 1);
            let shape = |id: i64| {
                let sql = format!("SELECT n, c, m, g FROM shapes WHERE id = {id}");
                rows(cassie, session, &sql)
            };
            assert_eq!(shape(2), shape(1));
        },
    );
}

#[test]
fn should_store_only_the_numbers_of_a_replayed_float_array() {
    // Arrange
    with_tables(
        &["CREATE TABLE readings (id INT PRIMARY KEY, samples FLOAT[])"],
        |cassie, session| {
            let replayed = |id: i64, element: &str| {
                let reading = serde_json::json!({"id": id, "samples": [[element], [1.5]]});
                let name = format!("reading-{id}");
                replay(cassie, "readings", vec![event(&name, &name, Some(reading))])
            };

            // Act
            let not_a_number = replayed(1, "NaN");
            let word = replayed(2, "many");

            // Assert
            assert_eq!(not_a_number.expect("NaN is a float"), 1);
            assert!(message(word).contains("event 'reading-2'"));
            assert_eq!(
                rows(cassie, session, "SELECT samples::text FROM readings"),
                vec![vec![Value::String("{{NaN},{1.5}}".to_owned())]]
            );
        },
    );
}

#[test]
fn should_refuse_a_replayed_field_the_table_does_not_have() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "qty": 1, "nmae": "x"});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "field 'nmae' is not defined");
}

#[test]
fn should_refuse_a_replayed_integer_out_of_range() {
    // Arrange
    let bad = serde_json::json!({"id": 2, "qty": 3_000_000_000_i64, "customer": 1});

    // Act
    let refusal = replay_after_a_good_order(bad);

    // Assert
    assert_nothing_published(&refusal, "integer out of range");
}

#[test]
fn should_fill_the_constant_default_of_an_omitted_column() {
    // Arrange
    with_orders(|cassie, session| {
        let order = serde_json::json!({"id": 1, "qty": 2, "customer": 1});

        // Act
        let applied = replay(cassie, "orders", vec![event("e1", "order-1", Some(order))]);

        // Assert
        assert_eq!(applied.expect("replay"), 1);
        assert_eq!(
            rows(cassie, session, "SELECT status, note FROM orders"),
            vec![vec![Value::String("new".to_string()), Value::Null]]
        );
    });
}

#[test]
fn should_preserve_both_kinds_of_null_in_replayed_json_defaults() {
    // Arrange
    with_tables(
        &["CREATE TABLE json_defaults (id INT, a JSON DEFAULT NULL, b JSONB DEFAULT 'null')"],
        |cassie, session| {
            let document = serde_json::json!({"id": 1});

            // Act
            let applied = replay(
                cassie,
                "json_defaults",
                vec![event("e1", "row-1", Some(document))],
            );

            // Assert
            assert_eq!(applied.expect("replay"), 1);
            assert_eq!(
                rows(
                    cassie,
                    session,
                    "SELECT a IS NULL, b IS NULL FROM json_defaults"
                ),
                vec![vec![Value::Bool(true), Value::Bool(false)]]
            );
        },
    );
}

#[test]
fn should_fill_the_constant_default_of_an_omitted_domain_column() {
    // Arrange
    with_tables(
        &[
            "CREATE DOMAIN grade_text AS TEXT DEFAULT 'b'",
            "CREATE TABLE graded (id INT, mark grade_text)",
        ],
        |cassie, session| {
            let row = serde_json::json!({"id": 1});

            // Act
            let applied = replay(cassie, "graded", vec![event("e1", "graded-1", Some(row))]);

            // Assert
            assert_eq!(applied.expect("replay"), 1);
            assert_eq!(
                rows(cassie, session, "SELECT mark FROM graded"),
                vec![vec![Value::String("b".to_string())]]
            );
        },
    );
}

#[test]
fn should_draw_no_sequence_value_for_a_replayed_row() {
    // Arrange
    with_tables(
        &["CREATE TABLE audit (id SERIAL PRIMARY KEY, title TEXT)"],
        |cassie, session| {
            let entry = serde_json::json!({"title": "alpha"});

            // Act
            let result = replay(cassie, "audit", vec![event("e1", "entry-1", Some(entry))]);

            // Assert
            assert!(message(result).contains("violates not-null constraint"));
            assert_eq!(
                rows(
                    cassie,
                    session,
                    "INSERT INTO audit (title) VALUES ('b') RETURNING id"
                ),
                vec![vec![Value::Int64(1)]]
            );
        },
    );
}

#[test]
fn should_evaluate_no_clock_default_for_a_replayed_row() {
    // Arrange
    with_tables(
        &["CREATE TABLE visits (title TEXT, seen TIMESTAMP DEFAULT now())"],
        |cassie, session| {
            let visit = serde_json::json!({"title": "alpha"});

            // Act
            let applied = replay(cassie, "visits", vec![event("e1", "visit-1", Some(visit))]);

            // Assert
            assert_eq!(applied.expect("replay"), 1);
            assert_eq!(
                rows(cassie, session, "SELECT seen FROM visits"),
                vec![vec![Value::Null]]
            );
        },
    );
}

#[test]
fn should_check_foreign_keys_after_the_whole_batch() {
    // Arrange
    with_tables(
        &["CREATE TABLE staff (id INT PRIMARY KEY, manager INT, \
           FOREIGN KEY (manager) REFERENCES staff (id))"],
        |cassie, session| {
            let report = serde_json::json!({"id": 2, "manager": 1});
            let manager = serde_json::json!({"id": 1, "manager": null});

            // Act
            let applied = replay(
                cassie,
                "staff",
                vec![
                    event("e1", "staff-2", Some(report)),
                    event("e2", "staff-1", Some(manager)),
                ],
            );

            // Assert
            assert_eq!(applied.expect("replay"), 2);
            assert_eq!(
                rows(cassie, session, "SELECT count(*) FROM staff"),
                vec![vec![Value::Int64(2)]]
            );
        },
    );
}

#[test]
fn should_delete_a_referenced_row_together_with_its_references() {
    // Arrange
    with_tables(
        &["CREATE TABLE crew (id INT PRIMARY KEY, lead INT, \
           FOREIGN KEY (lead) REFERENCES crew (id))"],
        |cassie, session| {
            replay(
                cassie,
                "crew",
                vec![
                    event("e1", "crew-1", Some(serde_json::json!({"id": 1}))),
                    event(
                        "e2",
                        "crew-2",
                        Some(serde_json::json!({"id": 2, "lead": 1})),
                    ),
                ],
            )
            .expect("seed");

            // Act
            let applied = replay(
                cassie,
                "crew",
                vec![event("e3", "crew-1", None), event("e4", "crew-2", None)],
            );

            // Assert
            assert_eq!(applied.expect("replay"), 2);
            assert_eq!(
                rows(cassie, session, "SELECT count(*) FROM crew"),
                vec![vec![Value::Int64(0)]]
            );
        },
    );
}

/// Customer 7 arrives by replay and one order references it.
fn seed_referenced_customer(cassie: &Cassie, session: &CassieSession) {
    let customer = serde_json::json!({"id": 7});
    replay(
        cassie,
        "customers",
        vec![event("c1", "customer-7", Some(customer))],
    )
    .expect("seed customer");
    cassie
        .execute_sql(
            session,
            "INSERT INTO orders (id, qty, customer) VALUES (1, 1, 7)",
            vec![],
        )
        .expect("seed order");
}

#[test]
fn should_refuse_to_replay_the_delete_of_a_referenced_row() {
    // Arrange
    with_orders(|cassie, session| {
        seed_referenced_customer(cassie, session);

        // Act
        let result = replay(cassie, "customers", vec![event("c2", "customer-7", None)]);

        // Assert
        let message = message(result);
        assert!(message.contains("event 'c2'"), "{message}");
        assert!(
            message.contains("violates foreign key constraint"),
            "{message}"
        );
        assert_eq!(
            rows(cassie, session, "SELECT count(*) FROM customers"),
            vec![vec![Value::Int64(2)]]
        );
        assert!(!seen(cassie, "customers", "c2"));
    });
}

#[test]
fn should_refuse_to_replay_a_change_of_a_referenced_key() {
    // Arrange
    with_orders(|cassie, session| {
        seed_referenced_customer(cassie, session);
        let renumbered = serde_json::json!({"id": 8});

        // Act
        let result = replay(
            cassie,
            "customers",
            vec![event("c2", "customer-7", Some(renumbered))],
        );

        // Assert
        assert!(message(result).contains("violates foreign key constraint"));
        assert_eq!(
            rows(cassie, session, "SELECT id FROM customers ORDER BY id"),
            vec![vec![Value::Int64(1)], vec![Value::Int64(7)]]
        );
    });
}

#[test]
fn should_replay_the_delete_of_an_unreferenced_row() {
    // Arrange
    with_orders(|cassie, session| {
        seed_referenced_customer(cassie, session);
        replay(
            cassie,
            "customers",
            vec![event(
                "c2",
                "customer-9",
                Some(serde_json::json!({"id": 9})),
            )],
        )
        .expect("seed another customer");

        // Act
        let applied = replay(cassie, "customers", vec![event("c3", "customer-9", None)]);

        // Assert
        assert_eq!(applied.expect("replay"), 1);
    });
}

#[test]
fn should_apply_every_check_of_a_column_to_a_replayed_row() {
    // Arrange
    with_tables(
        &[
            "CREATE TABLE stock (qty INT CHECK (qty > 0))",
            "ALTER TABLE stock ADD CONSTRAINT stock_small CHECK (qty < 10)",
        ],
        |cassie, _session| {
            let row = serde_json::json!({"qty": -5});

            // Act
            let refused = message(replay(
                cassie,
                "stock",
                vec![event("e1", "stock-1", Some(row))],
            ));

            // Assert
            assert!(refused.contains("stock_qty_check"), "{refused}");
        },
    );
}

/// Refs #2603.
#[test]
fn should_check_a_foreign_key_over_two_columns_of_a_replayed_row() {
    // Arrange
    with_tables(
        &[
            "CREATE TABLE heads (tenant TEXT, num INT, PRIMARY KEY (tenant, num))",
            "INSERT INTO heads VALUES ('a', 1), ('b', 2)",
            "CREATE TABLE lines (id INT PRIMARY KEY, tenant TEXT, num INT, \
             FOREIGN KEY (tenant, num) REFERENCES heads)",
        ],
        |cassie, session| {
            let line = |num: i64| serde_json::json!({"id": num, "tenant": "a", "num": num});

            // Act
            let applied = replay(cassie, "lines", vec![event("e1", "l1", Some(line(1)))]);
            let refused = cassie.replay_projection_batch(ProjectionReplayBatch {
                projection: canonical_test_collection(cassie, "lines"),
                source_identity: SOURCE.to_string(),
                batch_id: "second".to_string(),
                lag: 0,
                events: vec![event("e2", "l2", Some(line(2)))],
            });

            // Assert
            assert_eq!(applied.expect("replay"), 1);
            assert!(refused.is_err(), "the parent ('a', 2) is missing");
            assert_eq!(
                rows(cassie, session, "SELECT count(*) FROM lines"),
                vec![vec![Value::Int64(1)]]
            );
        },
    );
}
