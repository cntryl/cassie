//! After a column got another type, an index has the definition and the keys of a
//! new index over the same rows.

use super::{entry_prefix, outcome};
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{BinaryOp, Expr};
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use cassie_storage::key_codec::append_index_entry_id;
use cassie_test_support::support_sql::canonical_test_collection;

/// Creates `table` with an index over `expression` and one with a condition on
/// it. Returns the first SQLSTATE that is an error, or `"ok"`.
fn create(fixture: &SqlFixture, table: &str, data_type: &str, expression: &str) -> String {
    [
        format!("CREATE TABLE {table} (id INT PRIMARY KEY, v {data_type}, w INT)"),
        format!("INSERT INTO {table} VALUES (1, 5, 2), (2, -7, 9), (3, NULL, 1)"),
        format!("CREATE INDEX {table}_e ON {table} (({expression}))"),
        format!("CREATE INDEX {table}_c ON {table} (id) WHERE ({expression}) IS NOT NULL"),
    ]
    .iter()
    .map(|sql| outcome(fixture, sql))
    .find(|outcome| outcome != "ok")
    .unwrap_or_else(|| "ok".to_owned())
}

/// The key of each row of a table, in the order of their ids.
type Keys = Vec<Option<Vec<u8>>>;

/// The definitions of both indexes of `table`, and the keys in them.
fn contents(fixture: &SqlFixture, table: &str) -> Vec<(String, Keys)> {
    let cassie = &fixture.cassie;
    let mut indexes = cassie
        .catalog
        .list_indexes(&canonical_test_collection(cassie, table));
    indexes.retain(cassie::catalog::IndexMeta::is_evaluated);
    indexes.sort_by(|left, right| left.name.cmp(&right.name));
    let rows = fixture.rows(&format!("SELECT _id FROM {table} ORDER BY id"));
    let mut contents = Vec::new();
    for index in indexes {
        let name = index.name.rsplit('.').next().expect("a name");
        let prefix = entry_prefix(cassie, table, name);
        let entries = cassie
            .midge
            .raw_scan_prefix(StorageFamily::Data, &prefix)
            .expect("scan the entries");
        let keys = rows.iter().map(|row| {
            let Value::String(id) = &row[0] else {
                panic!("a row id is a text");
            };
            let mut suffix = Vec::new();
            append_index_entry_id(&mut suffix, id);
            entries.iter().find_map(|(key, _)| {
                let key = key.strip_prefix(prefix.as_slice())?;
                key.strip_suffix(suffix.as_slice()).map(<[u8]>::to_vec)
            })
        });
        let definition = format!("{:?} {:?}", index.expressions, index.predicate);
        contents.push((definition, keys.collect()));
    }
    contents
}

/// How an index over an expression of a column with the type `old` differs, once
/// the column has another type, from an index that is created then.
fn differences(old: &str, expressions: &[&str]) -> String {
    let fixture = sql_fixture("evaluated-index-retyped", &[]);
    let mut differences = Vec::new();
    for (position, expression) in expressions.iter().enumerate() {
        for data_type in ["BIGINT", "NUMERIC"] {
            let retyped = format!("retyped_{data_type}_{position}").to_lowercase();
            let fresh = format!("fresh_{data_type}_{position}").to_lowercase();
            let created = create(&fixture, &retyped, old, expression);
            let expected = create(&fixture, &fresh, data_type, expression);
            let altered = outcome(
                &fixture,
                &format!(
                    "ALTER TABLE {retyped} ALTER COLUMN v TYPE {data_type} USING v::{data_type}"
                ),
            );
            let retyped = contents(&fixture, &retyped);
            let fresh = contents(&fixture, &fresh);
            // An operator that the new type does not have fails for both.
            let is_same = match expected.as_str() {
                "ok" => {
                    let has_keys = |(_, keys): &(String, Keys)| keys.iter().any(Option::is_some);
                    altered == "ok" && retyped == fresh && fresh.iter().all(has_keys)
                }
                _ => altered != "ok",
            };
            if created != "ok" || !is_same {
                differences.push(format!(
                    "{expression} as {data_type}: {created}, {altered}, {expected}\n  \
                     {retyped:?}\n  {fresh:?}"
                ));
            }
        }
    }
    differences.join("\n")
}

#[test]
fn should_match_a_new_index_for_every_kind_of_expression() {
    // Arrange
    let expressions = case_of_each!(Expr,
        // An index cannot have these, or not over an integer.
        none: [Expr::Param(_), Expr::Exists(_), Expr::Subquery(_), Expr::ArraySubscript { .. }],
        Expr::Column(_) => "v + w",
        Expr::StringLiteral(_) => "v::text || 'x'",
        Expr::NumberLiteral(_) => "v::float8 > 1.5",
        Expr::IntegerLiteral(_) => "v * 2",
        Expr::NumericLiteral(_) => "v * 1.5",
        Expr::BoolLiteral(_) => "coalesce(v > 1, false)",
        Expr::Null => "CASE WHEN v > 1 THEN NULL ELSE v END",
        Expr::Case { .. } => "CASE WHEN v > 1 THEN v ELSE w END",
        Expr::Binary { .. } => "v - w",
        Expr::TruthTest { .. } => "(v > 1) IS TRUE",
        Expr::IsNull { .. } => "v IS NULL",
        Expr::InList { .. } => "v IN (1, w)",
        Expr::Like { .. } => "v::text LIKE '5%'",
        Expr::Between { .. } => "v BETWEEN w AND 9",
        Expr::Not { .. } => "NOT (v > 1)",
        Expr::Cast { .. } => "v::bigint",
        Expr::Collate { .. } => "v::text COLLATE \"C\"",
        Expr::UnaryNumeric { .. } => "@ v",
        Expr::IntegerNegate { .. } => "-v",
        Expr::RowCompare(_) => "(v, w) < (9, 2)",
        Expr::Function(_) => "abs(v)",
    );

    // Act
    let differences = differences("INT", &expressions);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_match_a_new_index_for_every_operator() {
    // Arrange
    let operators = case_of_each!(BinaryOp,
        // These take no integer.
        none: [
            BinaryOp::ByteaConcat,
            BinaryOp::JsonbKeyExists,
            BinaryOp::JsonbKeyExistsAny,
            BinaryOp::JsonbKeyExistsAll,
            BinaryOp::JsonPathExists,
            BinaryOp::JsonPathMatch,
            BinaryOp::JsonbDeletePath,
            BinaryOp::JsonExtract { .. },
            BinaryOp::JsonbCompare { .. },
            BinaryOp::PgvectorCosine,
            BinaryOp::PgvectorL2,
            BinaryOp::PgvectorDot,
            BinaryOp::Typed { .. }
        ],
        BinaryOp::Eq => "v = 5",
        BinaryOp::NotEq => "v <> w",
        BinaryOp::IsDistinctFrom => "v IS DISTINCT FROM 5",
        BinaryOp::IsNotDistinctFrom => "v IS NOT DISTINCT FROM w",
        BinaryOp::Lt => "v < 1.5",
        BinaryOp::Lte => "v <= w",
        BinaryOp::Gt => "v > w::float8",
        BinaryOp::Gte => "v >= 5",
        BinaryOp::And => "v > 1 AND w > 1",
        BinaryOp::Or => "v > 1 OR w > 1",
        BinaryOp::Concat => "v::text || w::text",
        BinaryOp::Add => "v + 1",
        BinaryOp::Sub => "1 - v",
        BinaryOp::Mul => "v * w",
        BinaryOp::Div => "v / 2",
        BinaryOp::Bitwise { .. } => "v & 1",
        BinaryOp::Modulo => "v % 3",
        BinaryOp::Power => "v ^ 2",
        BinaryOp::Integer { .. } => "v << 1",
        BinaryOp::Like => "v::text LIKE '%5'",
        BinaryOp::Quantified { .. } => "v = ANY ('{5,7}'::int[])",
    );

    // Act
    let differences = differences("INT", &operators);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_match_a_new_index_for_nested_expressions() {
    // Arrange
    let expressions = [
        "abs(v)::bigint",
        "abs(v)::smallint",
        "abs(v) + 1",
        "abs(v + w)",
        "abs(-v)",
        "abs(abs(v))",
        "abs(v::bigint)",
        "(@ v)::bigint",
        "(@ v) + 1",
        "-(-v)",
        "coalesce(v, w)",
        "coalesce(v, 0)",
        "coalesce(v, 1.5)",
        "coalesce(v, 0.5::float8)",
        "coalesce(abs(v), w)",
        "CASE v WHEN 5 THEN 1.5 ELSE v END",
        "CASE WHEN w > 1 THEN v ELSE 0 END",
        "CASE WHEN w > 1 THEN v::bigint ELSE 0 END",
        "v::numeric + w",
        "v::float8 * 2",
        "length(v::text)",
        "v + 1 > 3 AND abs(v) < 100",
    ];

    // Act
    let differences = differences("INT", &expressions);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_match_a_new_index_after_a_float_becomes_exact() {
    // Arrange
    let expressions = [
        "v > 1.5",
        "v BETWEEN 1.5 AND 9",
        "v IN (1.5, 5)",
        "v < w",
        "w >= v AND v::text LIKE '5%'",
        "v < w::float8",
        "v BETWEEN w AND 9",
        "v IN (w, 5)",
        "v IS DISTINCT FROM w",
        "CASE v WHEN w THEN 1 ELSE 0 END",
        "(v, w) < (w, 2)",
        "v * 1.5",
        "coalesce(v, 1)",
        "coalesce(v, w)",
        "CASE WHEN v > 1.5 THEN v ELSE w END",
        "abs(v)",
        "@ v",
    ];

    // Act
    let differences = differences("DOUBLE PRECISION", &expressions);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
