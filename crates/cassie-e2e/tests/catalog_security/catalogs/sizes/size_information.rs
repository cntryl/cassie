




#[test]
fn should_format_bigint_size_with_null_input() {
    // Arrange
    let fixture = sql_fixture("issue-817-size-pretty-null-bigint", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT pg_catalog.pg_size_pretty(1048576::bigint) AS pretty, \
                    pg_catalog.pg_size_pretty(NULL::bigint) AS null_pretty",
        )
        .expect("format a selected bigint size and preserve NULL");

    // Assert
    assert_eq!(
        selected
            .columns()
            .iter()
            .map(|column| (column.name.as_str(), column.type_oid))
            .collect::<Vec<_>>(),
        vec![("pretty", 25), ("null_pretty", 25)]
    );
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("1024 kB".to_owned()), Value::Null]]
    );
}

#[test]
fn should_format_size_units_at_postgresql_boundaries() {
    // Arrange
    let fixture = sql_fixture("issue-817-size-pretty-unit-boundaries", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT pg_catalog.pg_size_pretty(10239::bigint) AS below_ten_kib, \
                    pg_catalog.pg_size_pretty(10240::bigint) AS ten_kib, \
                    pg_catalog.pg_size_pretty(-10240::bigint) AS negative_ten_kib",
        )
        .expect("format bigint byte counts across unit boundaries");

    // Assert
    assert_eq!(
        selected
            .columns()
            .iter()
            .map(|column| (column.name.as_str(), column.type_oid))
            .collect::<Vec<_>>(),
        vec![
            ("below_ten_kib", 25),
            ("ten_kib", 25),
            ("negative_ten_kib", 25),
        ]
    );
    assert_eq!(
        selected.rows(),
        vec![vec![
            Value::String("10239 bytes".to_owned()),
            Value::String("10 kB".to_owned()),
            Value::String("-10 kB".to_owned()),
        ]]
    );
}

#[test]
fn should_resolve_pg_size_pretty_over_aggregate_and_window_types() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2351-pg-size-pretty-aggregate-types",
        &["CREATE TABLE pc (n BIGINT)", "INSERT INTO pc VALUES (1024), (2048)"],
    );

    // Act
    let result = fixture.execute(
        "WITH c AS (SELECT sum(n) AS s FROM pc) \
         SELECT pg_size_pretty(s)::text FROM c",
    );
    let count = fixture.rows("SELECT pg_size_pretty(count(*))::text FROM pc");
    let sum_window = fixture.rows("SELECT pg_size_pretty(sum(n) OVER ())::text FROM pc");
    let count_window = fixture.rows("SELECT pg_size_pretty(count(*) OVER ())::text FROM pc");
    let avg = fixture.rows("SELECT pg_size_pretty(avg(n))::text FROM pc");
    let max = fixture.rows("SELECT pg_size_pretty(max(n))::text FROM pc");

    // Assert
    assert_eq!(result.expect("CTE aggregate").rows(), vec![vec![Value::String("3072 bytes".to_owned())]]);
    assert_eq!(count, vec![vec![Value::String("2 bytes".to_owned())]; 2]);
    assert_eq!(sum_window, vec![vec![Value::String("3072 bytes".to_owned())]; 2]);
    assert_eq!(
        count_window,
        vec![vec![Value::String("2 bytes".to_owned())]; 2]
    );
    assert_eq!(
        avg,
        vec![vec![Value::String("1536.0000000000000000 bytes".to_owned())]; 2]
    );
    assert_eq!(max, vec![vec![Value::String("2048 bytes".to_owned())]; 2]);
}
