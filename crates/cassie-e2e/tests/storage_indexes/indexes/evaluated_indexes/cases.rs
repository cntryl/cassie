//! Rows and expressions for the comparison of an index with a query.

/// `expression` has the value `value` in the rows `first` and `equal`, and
/// another one in the row `other`.
pub struct Case {
    pub columns: &'static str,
    pub expression: &'static str,
    pub first: &'static str,
    pub equal: &'static str,
    pub other: &'static str,
    pub value: &'static str,
}

const fn case(
    columns: &'static str,
    expression: &'static str,
    rows: [&'static str; 3],
    value: &'static str,
) -> Case {
    let [first, equal, other] = rows;
    Case {
        columns,
        expression,
        first,
        equal,
        other,
        value,
    }
}

/// An expression over every type that a column can have.
pub const TYPES: &[Case] = &[
    case("v SMALLINT", "abs(v)", ["-5", "5", "6"], "5"),
    case("v INT", "abs(v)", ["-5", "5", "6"], "5"),
    case("v BIGINT", "v * 2", ["5", "5", "6"], "10"),
    case("v REAL", "v * 2", ["1.5", "1.5", "2.5"], "3"),
    case(
        "v DOUBLE PRECISION",
        "abs(v)",
        ["-1.5", "1.5", "2.5"],
        "1.5",
    ),
    case("v NUMERIC", "abs(v)", ["-1.50", "1.5", "2"], "1.5"),
    case(
        "v NUMERIC(10, 2), w NUMERIC(10, 2)",
        "v * w",
        ["2, 3", "3, 2", "2, 2"],
        "6",
    ),
    case("v BOOLEAN", "NOT v", ["true", "true", "false"], "false"),
    case("v TEXT", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case("v VARCHAR(10)", "upper(v)", ["'Ab'", "'aB'", "'c'"], "'AB'"),
    case("v CHAR(4)", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case(
        "v UUID",
        "v::text",
        [
            "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
            "'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
        ],
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
    ),
    case(
        "v BYTEA",
        "coalesce(v, v)",
        ["'\\xAB'", "'\\xab'", "'\\xcd'"],
        "'\\xab'::bytea",
    ),
    case(
        "v DATE",
        "v + 1",
        ["'2024-01-31'", "'2024-1-31'", "'2024-02-01'"],
        "DATE '2024-02-01'",
    ),
    case(
        "v TIME",
        "v::text",
        ["'10:00'", "'10:00:00'", "'11:00'"],
        "'10:00:00'",
    ),
    case(
        "v TIMETZ",
        "coalesce(v, v)",
        ["'10:00+00'", "'10:00:00+00'", "'11:00+00'"],
        "TIMETZ '10:00+00'",
    ),
    case(
        "v TIMESTAMP",
        "v::date",
        [
            "'2024-01-01 10:00'",
            "'2024-01-01 11:00'",
            "'2024-01-02 10:00'",
        ],
        "DATE '2024-01-01'",
    ),
    case(
        "v TIMESTAMPTZ, w TIMESTAMPTZ",
        "coalesce(v, w)",
        [
            "NULL, '2024-01-01 00:00+00'",
            "'2024-01-01 01:00+01', NULL",
            "'2024-01-02 00:00+00', NULL",
        ],
        "TIMESTAMPTZ '2024-01-01 00:00+00'",
    ),
    case(
        "v INTERVAL",
        "v * 2",
        ["'1 day'", "'24 hours'", "'2 days'"],
        "INTERVAL '2 days'",
    ),
    case(
        "v TEXT[]",
        "v[1]",
        ["ARRAY['x','a']", "ARRAY['x','b']", "ARRAY['y','a']"],
        "'x'",
    ),
    case(
        "v INT[]",
        "v[2]",
        ["ARRAY[1, 7]", "ARRAY[2, 7]", "ARRAY[1, 8]"],
        "7",
    ),
    case(
        "v NUMERIC[]",
        "v[1]",
        ["'{1.50}'", "'{1.5,2}'", "'{2}'"],
        "1.5",
    ),
    case(
        "v DATE[]",
        "v[1]",
        [
            "'{2024-01-01}'",
            "'{2024-01-01,2024-01-02}'",
            "'{2024-01-03}'",
        ],
        "DATE '2024-01-01'",
    ),
    case(
        "v JSON",
        "v ->> 'a'",
        [
            "'{\"a\":\"x\",\"b\":1}'",
            "'{\"a\":\"x\",\"b\":2}'",
            "'{\"a\":\"y\"}'",
        ],
        "'x'",
    ),
    case(
        "v JSONB",
        "v ->> 'a'",
        [
            "'{\"a\":\"x\",\"b\":1}'",
            "'{\"a\":\"x\",\"b\":2}'",
            "'{\"a\":\"y\"}'",
        ],
        "'x'",
    ),
    case(
        "v JSONB",
        "v -> 'a'",
        ["'{\"a\":1.0}'", "'{\"a\":1}'", "'{\"a\":2}'"],
        "'1'::jsonb",
    ),
    case(
        "v INET",
        "coalesce(v, v)",
        ["'10.0.0.1'", "'10.0.0.1/32'", "'10.0.0.2'"],
        "'10.0.0.1'::inet",
    ),
    case(
        "v MACADDR",
        "coalesce(v, v)",
        [
            "'08:00:2b:01:02:03'",
            "'08-00-2b-01-02-03'",
            "'08:00:2b:01:02:04'",
        ],
        "'08:00:2b:01:02:03'::macaddr",
    ),
    case(
        "v mood",
        "coalesce(v, v)",
        ["'happy'", "'happy'", "'sad'"],
        "'happy'::mood",
    ),
    case("v amount", "abs(v)", ["-1.50", "1.5", "2"], "1.5"),
    case(
        "v pair",
        "v IS NULL",
        ["NULL", "NULL", "ROW(1, 'a')"],
        "true",
    ),
    case("v NAME", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case("v VARCHAR", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case("v OID", "v::text", ["7", "7", "8"], "'7'"),
    case(
        "v REGCLASS",
        "v IS NULL",
        ["NULL", "NULL", "'pg_class'"],
        "true",
    ),
    case("v JSONPATH", "v IS NULL", ["NULL", "NULL", "'$.a'"], "true"),
    case(
        "v CIDR",
        "coalesce(v, v)",
        ["'10.0.0.0/8'", "'10/8'", "'11.0.0.0/8'"],
        "'10.0.0.0/8'::cidr",
    ),
    case(
        "v MACADDR8",
        "coalesce(v, v)",
        [
            "'08:00:2b:01:02:03:04:05'",
            "'08-00-2b-01-02-03-04-05'",
            "'08:00:2b:01:02:03:04:06'",
        ],
        "'08:00:2b:01:02:03:04:05'::macaddr8",
    ),
    case(
        "v PG_LSN",
        "coalesce(v, v)",
        ["'16/B374D848'", "'16/b374d848'", "'16/B374D849'"],
        "'16/B374D848'::pg_lsn",
    ),
    case(
        "v BIT(4)",
        "coalesce(v, v)",
        ["B'1010'", "'1010'", "B'1011'"],
        "B'1010'",
    ),
    case(
        "v VARBIT",
        "coalesce(v, v)",
        ["B'101'", "'101'", "B'1011'"],
        "B'101'",
    ),
    case(
        "v VECTOR(2)",
        "v IS NULL",
        ["NULL", "NULL", "'[1,2]'"],
        "true",
    ),
    case(
        "v TIME(0)",
        "v::text",
        ["'10:00:00.2'", "'10:00:00.1'", "'11:00'"],
        "'10:00:00'",
    ),
    case(
        "v TIMETZ(0)",
        "coalesce(v, v)",
        ["'10:00:00.2+00'", "'10:00:00.1+00'", "'11:00+00'"],
        "TIMETZ '10:00:00+00'",
    ),
    case(
        "v TIMESTAMP(0)",
        "v + INTERVAL '1 day'",
        [
            "'2024-01-01 10:00:00.2'",
            "'2024-01-01 10:00:00.1'",
            "'2024-01-02'",
        ],
        "TIMESTAMP '2024-01-02 10:00:00'",
    ),
    case(
        "v TIMESTAMPTZ(0)",
        "coalesce(v, v)",
        [
            "'2024-01-01 10:00:00.2+00'",
            "'2024-01-01 11:00:00.1+01'",
            "'2024-01-02+00'",
        ],
        "TIMESTAMPTZ '2024-01-01 10:00:00+00'",
    ),
    case(
        "v INTERVAL(0)",
        "v * 2",
        ["'00:00:01.2'", "'00:00:01.1'", "'00:00:02'"],
        "INTERVAL '2 seconds'",
    ),
];

/// An element of an array over every type that has its own keys, and domains.
pub const ELEMENTS: &[Case] = &[
    case(
        "v BOOLEAN[]",
        "v[1]",
        ["'{t,f}'", "'{true}'", "'{f}'"],
        "true",
    ),
    case(
        "v UUID[]",
        "v[1]",
        [
            "'{A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11}'",
            "'{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11,NULL}'",
            "'{b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}'",
        ],
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid",
    ),
    case(
        "v BYTEA[]",
        "v[1]",
        [
            "ARRAY['\\xAB'::bytea]",
            "ARRAY['\\xab'::bytea, '\\x01'::bytea]",
            "ARRAY['\\xcd'::bytea]",
        ],
        "'\\xab'::bytea",
    ),
    case(
        "v REAL[]",
        "v[1]",
        ["'{1.5}'", "'{1.50,2}'", "'{2}'"],
        "1.5::real",
    ),
    case(
        "v INTERVAL[]",
        "v[1]",
        ["'{1 day}'", "'{24 hours,1 day}'", "'{2 days}'"],
        "INTERVAL '1 day'",
    ),
    case(
        "v TIMESTAMPTZ[]",
        "v[1]",
        [
            "'{2024-01-01 00:00+00}'",
            "'{2024-01-01 01:00+01,NULL}'",
            "'{2024-01-02 00:00+00}'",
        ],
        "TIMESTAMPTZ '2024-01-01 00:00+00'",
    ),
    case(
        "v JSONB[]",
        "v[1]",
        [
            "ARRAY['{\"a\":1.0}'::jsonb]",
            "ARRAY['{\"a\":1}'::jsonb, '2'::jsonb]",
            "ARRAY['{\"a\":2}'::jsonb]",
        ],
        "'{\"a\":1}'::jsonb",
    ),
    case(
        "v mood[]",
        "v[1]",
        ["'{happy}'", "'{happy,sad}'", "'{sad}'"],
        "'happy'::mood",
    ),
    case(
        "v amount[]",
        "v[1]",
        ["'{1.50}'", "'{1.5,2}'", "'{2}'"],
        "1.5",
    ),
    case(
        "v TEXT[][]",
        "v[1][2]",
        ["'{{a,x}}'", "'{{b,x}}'", "'{{a,y}}'"],
        "'x'",
    ),
    case(
        "v TEXT[]",
        "v[1:2]",
        ["'{x,y}'", "'{x,y,z}'", "'{x}'"],
        "ARRAY['x', 'y']",
    ),
    case(
        "v due",
        "v + 1",
        ["'2024-01-31'", "'2024-1-31'", "'2024-02-01'"],
        "DATE '2024-02-01'",
    ),
    case("v labels", "v[1]", ["'{x,a}'", "'{x,b}'", "'{y}'"], "'x'"),
];

/// Every other kind of expression that an index accepts, over a type whose
/// values and stored text compare differently where there is one.
pub const KINDS: &[Case] = &[
    case("v TEXT", "v || '!'", ["'a'", "'a'", "'b'"], "'a!'"),
    case("v TEXT", "length(v)", ["'ab'", "'cd'", "'abc'"], "2"),
    case(
        "v TEXT",
        "substring(v, 1, 2)",
        ["'abc'", "'abd'", "'xyz'"],
        "'ab'",
    ),
    case("v TEXT", "trim(v)", ["' a'", "'a '", "'b'"], "'a'"),
    case(
        "v TEXT, w TEXT",
        "concat(v, w)",
        ["'a', 'bc'", "'ab', 'c'", "'x', 'y'"],
        "'abc'",
    ),
    case(
        "v TEXT",
        "coalesce(v, 'none')",
        ["NULL", "'none'", "'x'"],
        "'none'",
    ),
    case("v TEXT", "v LIKE 'a%'", ["'ab'", "'ac'", "'b'"], "true"),
    case("v TEXT", "v COLLATE \"C\"", ["'a'", "'a'", "'b'"], "'a'"),
    case("v INT", "v::text", ["7", "7", "8"], "'7'"),
    case(
        "v NUMERIC",
        "CASE WHEN v > 9 THEN 'big' ELSE 'small' END",
        ["10", "20", "2"],
        "'big'",
    ),
    case(
        "v NUMERIC",
        "CASE v WHEN 1.0 THEN 'one' ELSE 'more' END",
        ["1", "1.00", "2"],
        "'one'",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "v < w",
        ["9, 10", "9.5, 10", "10, 9"],
        "true",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "v > 5 AND w > 5",
        ["10, 10", "9, 20", "1, 1"],
        "true",
    ),
    case("v NUMERIC", "v BETWEEN 1 AND 5", ["10", "20", "2"], "false"),
    case("v NUMERIC", "v IN (1.0, 2)", ["1", "2", "3"], "true"),
    case(
        "v NUMERIC",
        "v IS DISTINCT FROM 1.0",
        ["1.00", "1", "2"],
        "false",
    ),
    case("v NUMERIC", "-v", ["1.50", "1.5", "2"], "-1.5"),
    case("v BOOLEAN", "v IS TRUE", ["true", "true", "false"], "true"),
    case(
        "v BOOLEAN",
        "coalesce(v, false)",
        ["NULL", "false", "true"],
        "false",
    ),
    case(
        "v INT",
        "CASE WHEN v > 9 THEN NULL ELSE v END",
        ["5", "5", "10"],
        "5",
    ),
    case("v DOUBLE PRECISION", "v * 1.5", ["1", "1.0", "2"], "1.5"),
    case(
        "v NUMERIC",
        "v > 9223372036854775808",
        ["9223372036854775809", "9223372036854775808.5", "5"],
        "true",
    ),
    case(
        "v mood",
        "v > 'sad'",
        ["'happy'", "'happy'", "'sad'"],
        "true",
    ),
    case(
        "v DATE",
        "v = '2024-1-31'",
        ["'2024-01-31'", "'2024-01-31'", "'2024-02-01'"],
        "true",
    ),
];

/// Every operator over numbers, text and truth values.
pub const OPERATORS: &[Case] = &[
    case("v NUMERIC", "v <> 1.0", ["2", "3", "1.00"], "true"),
    case("v NUMERIC", "v <= 9", ["9.0", "2", "10"], "true"),
    case("v NUMERIC", "v >= 9", ["10", "9.0", "2"], "true"),
    case(
        "v NUMERIC",
        "v IS NOT DISTINCT FROM 1.0",
        ["1.00", "1", "2"],
        "true",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "v = 1.0 OR w = 1.0",
        ["1, 5", "5, 1.00", "5, 5"],
        "true",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "(v, w) < (9, 2)",
        ["2, 5", "9.0, 1", "10, 1"],
        "true",
    ),
    case(
        "v NUMERIC",
        "v = ANY (ARRAY[1.0, 2.0])",
        ["1", "2.00", "3"],
        "true",
    ),
    case(
        "v NUMERIC",
        "v <> ALL (ARRAY[1.0, 2.0])",
        ["3", "4", "1"],
        "true",
    ),
    case("v NUMERIC", "v NOT IN (1.0, 2)", ["3", "4", "1"], "true"),
    case(
        "v NUMERIC",
        "v BETWEEN SYMMETRIC 10 AND 2",
        ["9", "2.0", "1"],
        "true",
    ),
    case("v NUMERIC", "v - 1", ["1.5", "1.50", "2"], "0.5"),
    case("v NUMERIC", "v / 2", ["3", "3.0", "4"], "1.5"),
    case("v NUMERIC", "v % 2", ["3", "5.0", "4"], "1"),
    case("v NUMERIC", "v ^ 2", ["1.5", "1.50", "2"], "2.25"),
    case("v INT", "-v", ["7", "7", "8"], "-7"),
    case("v INT", "v & 1", ["3", "5", "4"], "1"),
    case("v INT", "v | 1", ["4", "5", "6"], "5"),
    case("v INT", "v # 1", ["4", "4", "6"], "5"),
    case("v INT", "v << 1", ["4", "4", "6"], "8"),
    case("v INT", "v >> 1", ["4", "5", "6"], "2"),
    case("v INT", "~v", ["4", "4", "6"], "-5"),
    case("v TEXT", "v ILIKE 'A%'", ["'ab'", "'Ac'", "'b'"], "true"),
    case("v TEXT", "v NOT LIKE 'a%'", ["'b'", "'c'", "'ab'"], "true"),
    case(
        "v TEXT",
        "v LIKE 'a!%%' ESCAPE '!'",
        ["'a%b'", "'a%'", "'ab'"],
        "true",
    ),
    case(
        "v BOOLEAN",
        "v IS NOT TRUE",
        ["false", "NULL", "true"],
        "true",
    ),
    case(
        "v BOOLEAN",
        "v IS UNKNOWN",
        ["NULL", "NULL", "true"],
        "true",
    ),
];

/// Every operator over documents, bytes, networks and vectors.
pub const DOCUMENTS: &[Case] = &[
    case(
        "v JSONB",
        "v #> '{a,b}'",
        [
            "'{\"a\":{\"b\":1.0}}'",
            "'{\"a\":{\"b\":1}}'",
            "'{\"a\":1}'",
        ],
        "'1'::jsonb",
    ),
    case(
        "v JSONB",
        "v #>> '{a,b}'",
        [
            "'{\"a\":{\"b\":\"x\"}}'",
            "'{\"a\":{\"b\":\"x\"},\"c\":1}'",
            "'{\"a\":1}'",
        ],
        "'x'",
    ),
    case(
        "v JSONB",
        "v ? 'a'",
        ["'{\"a\":1}'", "'{\"a\":2}'", "'{\"b\":1}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v ?| ARRAY['a', 'b']",
        ["'{\"a\":1}'", "'{\"b\":2}'", "'{\"c\":1}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v ?& ARRAY['a', 'b']",
        ["'{\"a\":1,\"b\":1}'", "'{\"b\":2,\"a\":1}'", "'{\"a\":1}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v @? '$.a'",
        ["'{\"a\":1}'", "'{\"a\":2}'", "'{\"b\":1}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v @@ '$.a == 1'",
        ["'{\"a\":1}'", "'{\"a\":1.0}'", "'{\"a\":2}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v #- '{a}'",
        [
            "'{\"a\":1,\"b\":1}'",
            "'{\"a\":2,\"b\":1.0}'",
            "'{\"b\":2}'",
        ],
        "'{\"b\":1}'::jsonb",
    ),
    case(
        "v JSONB",
        "v = '{\"a\":1}'",
        ["'{\"a\":1}'", "'{\"a\":1.0}'", "'{\"a\":2}'"],
        "true",
    ),
    case(
        "v JSONB",
        "v < '{\"a\":2}'",
        ["'{\"a\":1}'", "'{\"a\":1.5}'", "'{\"a\":2}'"],
        "true",
    ),
    case(
        "v JSON",
        "(v -> 'a') IS NULL",
        ["'{\"b\":1}'", "'{\"c\":1}'", "'{\"a\":1}'"],
        "true",
    ),
    case(
        "v BYTEA",
        "v || '\\x01'::bytea",
        ["'\\xAB'", "'\\xab'", "'\\xcd'"],
        "'\\xab01'::bytea",
    ),
    case(
        "v INET",
        "v <<= '10.0.0.0/8'",
        ["'10.0.0.1'", "'10.1.0.0/16'", "'11.0.0.1'"],
        "true",
    ),
    case(
        "v INET",
        "v >>= '10.0.0.1'",
        ["'10.0.0.0/8'", "'10.0.0.1'", "'11.0.0.1'"],
        "true",
    ),
    case(
        "v INET",
        "v && '10.0.0.0/8'",
        ["'10.0.0.1'", "'10.1.0.0/16'", "'11.0.0.1'"],
        "true",
    ),
    case(
        "v VECTOR(2)",
        "v <-> '[1,2]'",
        ["'[1,2]'", "'[1.0,2.0]'", "'[3,4]'"],
        "0",
    ),
    case(
        "v VECTOR(2)",
        "v <=> '[1,0]'",
        ["'[1,0]'", "'[1.0,0]'", "'[0,1]'"],
        "0",
    ),
    case(
        "v VECTOR(2)",
        "v <#> '[1,2]'",
        ["'[1,2]'", "'[3,1]'", "'[0,1]'"],
        "-5",
    ),
];
