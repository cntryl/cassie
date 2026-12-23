//! `SELECT *` lists the columns in `FROM` order, whatever order the joins run in.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const THREE: &[&str] = &["orders", "regions", "products"];
const FOUR: &[&str] = &["orders", "regions", "products", "channels"];

/// Four tables that match on the keys 1 and 2. `large` also holds rows that
/// join nothing.
fn tables(label: &str, large: Option<&str>) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TABLE orders (amount INT, region_key INT, product_key INT, channel_key INT, name TEXT)",
            "CREATE TABLE regions (region_key INT, name TEXT)",
            "CREATE TABLE products (product_key INT, name TEXT)",
            "CREATE TABLE channels (channel_key INT, name TEXT)",
            "INSERT INTO orders VALUES (10, 1, 1, 1, 'first'), (20, 2, 2, 2, 'second')",
            "INSERT INTO regions VALUES (1, 'north'), (2, 'south')",
            "INSERT INTO products VALUES (1, 'apple'), (2, 'pear')",
            "INSERT INTO channels VALUES (1, 'web'), (2, 'shop')",
        ],
    );
    if let Some(table) = large {
        let filler = match table {
            "orders" => "n, 100 + n, 100 + n, 100 + n, 'filler'",
            _ => "100 + n, 'filler'",
        };
        fixture
            .execute(&format!(
                "INSERT INTO {table} SELECT {filler} FROM generate_series(1, 40) AS s(n)"
            ))
            .expect("filler rows");
    }
    fixture
}

/// `tables` joined in the given order, each table's key matched to `orders`.
fn from_clause(tables: &[&str], aliased: bool) -> String {
    let name = |table: &str| {
        if aliased {
            format!("{table}_a")
        } else {
            table.to_owned()
        }
    };
    let relation = |table: &str| {
        if aliased {
            format!("{table} {table}_a")
        } else {
            table.to_owned()
        }
    };
    let matching = |table: &str| {
        let key = format!("{}_key", table.trim_end_matches('s'));
        format!("{}.{key} = {}.{key}", name(table), name("orders"))
    };
    let mut from = relation(tables[0]);
    for (position, table) in tables.iter().enumerate().skip(1) {
        let before = &tables[..position];
        let conditions = if *table == "orders" {
            before.iter().map(|other| matching(other)).collect()
        } else if before.contains(&"orders") {
            vec![matching(table)]
        } else {
            Vec::new()
        };
        let condition = if conditions.is_empty() {
            "true".to_owned()
        } else {
            conditions.join(" AND ")
        };
        from = format!("{from} JOIN {} ON {condition}", relation(table));
    }
    from
}

/// The column names and the sorted rows of `query`.
fn shape(fixture: &SqlFixture, query: &str) -> Shape {
    let result = fixture
        .execute(query)
        .unwrap_or_else(|error| panic!("{query}: {error}"));
    let columns = result
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let mut rows = result
        .rows()
        .iter()
        .map(|row| format!("{row:?}"))
        .collect::<Vec<_>>();
    rows.sort_unstable();
    (columns, rows)
}

type Shape = (Vec<String>, Vec<String>);

/// The answers without and with aliases, which are never reordered.
fn answers(fixture: &SqlFixture, tables: &[&str]) -> (Shape, Shape) {
    let of = |aliased| format!("SELECT * FROM {}", from_clause(tables, aliased));
    (shape(fixture, &of(false)), shape(fixture, &of(true)))
}

/// One fixture per table, in which that table is the largest.
trait Largest {
    fn map_fixtures(&self, label: &str) -> Vec<SqlFixture>;
}

impl Largest for [&str] {
    fn map_fixtures(&self, label: &str) -> Vec<SqlFixture> {
        self.iter()
            .map(|large| tables(&format!("star_order_{label}_{large}"), Some(large)))
            .collect()
    }
}

#[test]
fn should_keep_from_order_for_three_tables_whichever_is_largest() {
    // Arrange
    let fixtures = THREE.map_fixtures("three");

    // Act
    let answers = fixtures
        .iter()
        .map(|fixture| answers(fixture, THREE))
        .collect::<Vec<_>>();

    // Assert
    for (large, (plain, aliased)) in THREE.iter().zip(answers) {
        assert_eq!(plain, aliased, "{large}");
    }
}

#[test]
fn should_keep_from_order_for_four_tables_whichever_is_largest() {
    // Arrange
    let fixtures = FOUR.map_fixtures("four");

    // Act
    let answers = fixtures
        .iter()
        .map(|fixture| answers(fixture, FOUR))
        .collect::<Vec<_>>();

    // Assert
    for (large, (plain, aliased)) in FOUR.iter().zip(answers) {
        assert_eq!(plain, aliased, "{large}");
    }
}

#[test]
fn should_keep_from_order_given_equal_estimates_and_empty_tables() {
    // Arrange
    let equal = tables("star_order_equal", None);
    let empty = tables("star_order_empty", None);
    for table in FOUR {
        empty
            .execute(&format!("DELETE FROM {table}"))
            .expect("empty table");
    }
    let orders: [&[&str]; 2] = [
        &["regions", "orders", "products"],
        &["regions", "channels", "orders"],
    ];

    // Act
    let answers = [&equal, &empty]
        .into_iter()
        .flat_map(|fixture| orders.map(|tables| answers(fixture, tables)))
        .collect::<Vec<_>>();

    // Assert
    for (plain, aliased) in answers {
        assert_eq!(plain, aliased);
    }
}

#[test]
fn should_still_reorder_the_joins_under_a_wildcard() {
    // Arrange
    let fixture = tables("star_order_reorders", None);
    for table in FOUR {
        fixture
            .execute(&format!("DELETE FROM {table}"))
            .expect("empty table");
    }
    let query = format!(
        "EXPLAIN SELECT * FROM {}",
        from_clause(&["regions", "orders", "products"], false)
    );

    // Act
    let plan = format!("{:?}", fixture.rows(&query));

    // Assert
    assert!(
        plan.contains("join_order=orders>products>regions"),
        "{plan}"
    );
}

#[test]
fn should_keep_from_order_beside_other_select_items() {
    // Arrange
    let fixture = tables("star_order_mixed", Some("orders"));
    let plain = "SELECT *, 1 AS one, orders.name AS again, * FROM orders \
        JOIN regions ON regions.region_key = orders.region_key \
        JOIN products ON products.product_key = orders.product_key";
    let aliased = "SELECT *, 1 AS one, o.name AS again, * FROM orders o \
        JOIN regions r ON r.region_key = o.region_key \
        JOIN products p ON p.product_key = o.product_key";

    // Act
    let actual = shape(&fixture, plain);
    let expected = shape(&fixture, aliased);
    let counted = fixture.rows(&format!(
        "SELECT count(*) FROM {}",
        from_clause(THREE, false)
    ));

    // Assert
    assert_eq!(actual, expected);
    assert_eq!(counted, vec![vec![cassie::types::Value::Int64(2)]]);
}

#[test]
fn should_keep_from_order_given_comma_joins_filtered_in_where() {
    // Arrange
    let fixture = tables("star_order_comma", Some("orders"));
    let filter = "r.region_key = o.region_key AND p.product_key = o.product_key";
    let plain = "SELECT * FROM orders, regions, products \
        WHERE regions.region_key = orders.region_key \
        AND products.product_key = orders.product_key";
    let aliased = format!("SELECT * FROM orders o, regions r, products p WHERE {filter}");

    // Act
    let actual = shape(&fixture, plain);

    // Assert
    assert_eq!(actual, shape(&fixture, &aliased));
}

#[test]
fn should_keep_each_union_all_field_in_its_own_column() {
    // Arrange
    let fixture = tables("star_order_union", Some("orders"));
    for sql in [
        "CREATE TABLE archived (amount INT, region_key INT, product_key INT, channel_key INT, name TEXT)",
        "INSERT INTO archived VALUES (30, 1, 2, 1, 'old')",
    ] {
        fixture.execute(sql).expect("archive");
    }
    let side = |table: &str, a: &str| {
        let alias = |name: &str| format!("{name}{a}");
        let declare = |name: &str| {
            if a.is_empty() {
                name.to_owned()
            } else {
                format!("{name} {name}{a}")
            }
        };
        format!(
            "SELECT * FROM {} JOIN {} ON {}.region_key = {}.region_key \
             JOIN {} ON {}.product_key = {}.product_key",
            declare(table),
            declare("regions"),
            alias("regions"),
            alias(table),
            declare("products"),
            alias("products"),
            alias(table),
        )
    };

    for (left, right) in [("orders", "archived"), ("archived", "orders")] {
        // Act
        let actual = shape(
            &fixture,
            &format!("{} UNION ALL {}", side(left, ""), side(right, "")),
        );
        let expected = shape(
            &fixture,
            &format!("{} UNION ALL {}", side(left, "_a"), side(right, "_a")),
        );

        // Assert
        assert_eq!(actual, expected, "{left} then {right}");
    }
}

#[test]
fn should_keep_from_order_given_declared_ids_a_schema_and_a_view() {
    // Arrange
    let fixture = tables("star_order_schema_view", Some("orders"));
    for sql in [
        "CREATE SCHEMA app",
        "CREATE TABLE app.regions (id INT, region_key INT)",
        "INSERT INTO app.regions VALUES (7, 1), (8, 2)",
        "CREATE VIEW product_view AS SELECT product_key, name AS product_name FROM products",
    ] {
        fixture.execute(sql).expect("schema and view");
    }
    let plain = "SELECT * FROM orders \
        JOIN app.regions ON app.regions.region_key = orders.region_key \
        JOIN product_view ON product_view.product_key = orders.product_key";
    let aliased = "SELECT * FROM orders o \
        JOIN app.regions r ON r.region_key = o.region_key \
        JOIN product_view p ON p.product_key = o.product_key";

    // Act
    let actual = shape(&fixture, plain);

    // Assert
    assert_eq!(actual, shape(&fixture, aliased));
}

#[test]
fn should_insert_a_joined_wildcard_in_from_order() {
    // Arrange
    let fixture = tables("star_order_insert", Some("orders"));
    fixture
        .execute(
            "CREATE TABLE flat (o_id TEXT, amount INT, region_key INT, product_key INT, \
             channel_key INT, name TEXT, r_id TEXT, r_key INT, r_name TEXT, \
             p_id TEXT, p_key INT, p_name TEXT)",
        )
        .expect("destination");

    // Act
    fixture
        .execute(&format!(
            "INSERT INTO flat SELECT * FROM {}",
            from_clause(THREE, false)
        ))
        .expect("insert joined rows");

    // Assert
    assert_eq!(
        shape(&fixture, "SELECT amount, r_name, p_name FROM flat").1,
        shape(
            &fixture,
            "SELECT o.amount, r.name, p.name FROM orders o \
             JOIN regions r ON r.region_key = o.region_key \
             JOIN products p ON p.product_key = o.product_key",
        )
        .1
    );
}

#[test]
fn should_list_a_column_added_after_the_plan_was_cached() {
    // Arrange
    let fixture = tables("star_order_added", Some("orders"));
    let before = answers(&fixture, THREE);

    // Act
    fixture
        .execute("ALTER TABLE regions ADD COLUMN zone TEXT")
        .expect("add column");
    let after = answers(&fixture, THREE);

    // Assert
    assert_eq!(before.0, before.1);
    assert_eq!(after.0, after.1);
    assert_eq!(after.0 .0.len(), before.0 .0.len() + 1);
}

#[test]
fn should_answer_a_qualified_star_over_an_inlined_joined_wildcard() {
    // Arrange
    let fixture = tables("star_order_inlined", Some("orders"));
    let query = |mode: &str, from: &str| {
        format!("WITH c AS {mode} (SELECT * FROM {from}) SELECT c.* FROM c")
    };
    let expected = shape(&fixture, &query("", &from_clause(THREE, true)));

    // Act
    let plain = shape(
        &fixture,
        &query("NOT MATERIALIZED", &from_clause(THREE, false)),
    );
    let aliased = shape(
        &fixture,
        &query("NOT MATERIALIZED", &from_clause(THREE, true)),
    );

    // Assert
    assert_eq!(plain, expected);
    assert_eq!(aliased, expected);
}
