//! The type that the elements of `ARRAY[...]` have in common (#2448,
//! `PostgreSQL` 18.6): it has a length or precision only when each element has it.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn lengths(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE DOMAIN short AS VARCHAR(3)",
            "CREATE DOMAIN price AS NUMERIC(6,2)",
            "CREATE TABLE s (id INT PRIMARY KEY, code VARCHAR(3), p NUMERIC(6,2), ch CHAR(4), \
             ch2 CHAR(2), t TEXT, tm0 TIME(0), tm TIME, ts3 TIMESTAMP(3), ts TIMESTAMP, \
             tz0 TIMESTAMPTZ(0), tz TIMESTAMPTZ, bits BIT(3), vb VARBIT(9), dv short, dn price)",
            "INSERT INTO s VALUES (1, 'abc', 12.34, 'ab', 'x', 'long text', '03:04:05', \
             '03:04:05.123456', '2026-01-02 03:04:05.123', '2026-01-02 03:04:05.123456', \
             '2026-01-02 03:04:05+00', '2026-01-02 03:04:05.123456+00', B'101', B'10110', \
             'xyz', 3.21)",
            "CREATE TABLE w (id INT PRIMARY KEY, c TEXT)",
            "INSERT INTO w VALUES (1, 'o')",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

/// The first value of the first row of `query` as text.
fn text(fixture: &SqlFixture, query: &str) -> String {
    match &fixture.rows(query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

const DOMAIN_ARRAYS: [(&str, &str, &str, &str); 5] = [
    (
        "char",
        "ARRAY[c, 'xyz123']",
        "ARRAY[s.c, 'xyz123']",
        "{\"ab  \",xyz123}",
    ),
    (
        "bit",
        "ARRAY[b, B'10110']",
        "ARRAY[s.b, B'10110']",
        "{101,10110}",
    ),
    (
        "time",
        "ARRAY[tm, '01:02:03.456']",
        "ARRAY[s.tm, '01:02:03.456']",
        "{03:04:05,01:02:03.456}",
    ),
    (
        "timestamp",
        "ARRAY[ts, '2026-01-02 03:04:05.654321']",
        "ARRAY[s.ts, '2026-01-02 03:04:05.654321']",
        "{\"2026-01-02 03:04:05.123\",\"2026-01-02 03:04:05.654321\"}",
    ),
    (
        "timestamptz",
        "ARRAY[tz, '2026-01-02 03:04:05.654321+00']",
        "ARRAY[s.tz, '2026-01-02 03:04:05.654321+00']",
        "{\"2026-01-02 03:04:05+00\",\"2026-01-02 03:04:05.654321+00\"}",
    ),
];

fn domain_array_fixture(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE DOMAIN char_domain AS CHAR(4)",
            "CREATE DOMAIN bit_domain AS BIT(3)",
            "CREATE DOMAIN time_domain AS TIME(0)",
            "CREATE DOMAIN timestamp_domain AS TIMESTAMP(3)",
            "CREATE DOMAIN timestamptz_domain AS TIMESTAMPTZ(0)",
            "CREATE TABLE domain_values (id INT PRIMARY KEY, c char_domain, b bit_domain, \
             tm time_domain, ts timestamp_domain, tz timestamptz_domain, target_c CHAR(8), \
             target_bits BIT VARYING(8), target_time TIME(6), target_timestamp TIMESTAMP(6), \
             target_timestamptz TIMESTAMPTZ(6))",
            "INSERT INTO domain_values VALUES (1, 'ab', B'101', '03:04:05', \
             '2026-01-02 03:04:05.123', '2026-01-02 03:04:05+00', 'xyz123', B'10110', \
             '01:02:03.456', '2026-01-02 03:04:05.654321', \
             '2026-01-02 03:04:05.654321+00')",
            "CREATE TABLE inserted_arrays (kind TEXT PRIMARY KEY, stored TEXT)",
            "CREATE TABLE write_targets (kind TEXT PRIMARY KEY, updated TEXT, merged TEXT)",
            "INSERT INTO write_targets VALUES ('char', 'initial', 'initial'), \
             ('bit', 'initial', 'initial'), ('time', 'initial', 'initial'), \
             ('timestamp', 'initial', 'initial'), ('timestamptz', 'initial', 'initial')",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

fn insert_domain_arrays(fixture: &SqlFixture) {
    for (kind, _, source_array, _) in DOMAIN_ARRAYS {
        let statement = format!(
            "INSERT INTO inserted_arrays SELECT '{kind}', {source_array}::text \
             FROM domain_values s WHERE s.id = 1"
        );
        fixture
            .execute(&statement)
            .expect("insert the domain array");
    }
}

fn update_domain_arrays(fixture: &SqlFixture) {
    for (kind, _, source_array, _) in DOMAIN_ARRAYS {
        let statement = format!(
            "UPDATE write_targets SET updated = {source_array}::text FROM domain_values s \
             WHERE write_targets.kind = '{kind}' AND s.id = 1"
        );
        fixture
            .execute(&statement)
            .expect("update with the domain array");
    }
}

fn merge_domain_arrays(fixture: &SqlFixture) {
    for (kind, _, source_array, _) in DOMAIN_ARRAYS {
        let statement = format!(
            "MERGE INTO write_targets AS target USING domain_values AS s \
             ON target.kind = '{kind}' AND s.id = 1 \
             WHEN MATCHED THEN UPDATE SET merged = {source_array}::text"
        );
        fixture
            .execute(&statement)
            .expect("merge with the domain array");
    }
}

fn assert_stored_domain_arrays(fixture: &SqlFixture, table: &str, column: &str) {
    let found = DOMAIN_ARRAYS.map(|(kind, _, _, _)| {
        (
            kind,
            text(
                fixture,
                &format!("SELECT {column} FROM {table} WHERE kind = '{kind}'"),
            ),
        )
    });
    let expected = DOMAIN_ARRAYS.map(|(kind, _, _, value)| (kind, value.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_keep_a_literal_whole_beside_a_column_with_a_length() {
    // Arrange
    let fixture = lengths("array-literal-length");
    let arrays = [
        ("ARRAY[code, 'long text']", "{abc,\"long text\"}"),
        ("ARRAY['long text', code]", "{\"long text\",abc}"),
        ("ARRAY[p, '1.23456']", "{12.34,1.23456}"),
        ("ARRAY['xyz123', ch]", "{xyz123,\"ab  \"}"),
        ("ARRAY[ch, 'x']", "{\"ab  \",x}"),
        ("ARRAY[tm0, '01:02:03.456']", "{03:04:05,01:02:03.456}"),
        (
            "ARRAY[ts3, '2026-01-02 03:04:05.654321']",
            "{\"2026-01-02 03:04:05.123\",\"2026-01-02 03:04:05.654321\"}",
        ),
        (
            "ARRAY[tz0, '2026-01-02 03:04:05.654321+00']",
            "{\"2026-01-02 03:04:05+00\",\"2026-01-02 03:04:05.654321+00\"}",
        ),
        ("ARRAY[bits, '10110']", "{101,10110}"),
        ("ARRAY[dv, 'long text']", "{xyz,\"long text\"}"),
        ("ARRAY[dn, '1.23456']", "{3.21,1.23456}"),
        ("ARRAY[code, NULL]", "{abc,NULL}"),
    ];

    // Act
    let found = arrays.map(|(array, _)| {
        let selected = text(&fixture, &format!("SELECT {array}::text FROM s"));
        let writes = [
            format!("INSERT INTO w SELECT 1, {array} FROM s"),
            format!("UPDATE w SET c = {array} FROM s WHERE w.id = s.id"),
            format!("MERGE INTO w USING s ON s.id = w.id WHEN MATCHED THEN UPDATE SET c = {array}"),
        ];
        let stored = writes.map(|write| {
            if write.starts_with("INSERT") {
                fixture.execute("DELETE FROM w").expect("empty the target");
            } else {
                fixture
                    .execute("UPDATE w SET c = 'o'")
                    .expect("reset the target");
            }
            fixture.execute(&write).expect("store the array");
            text(&fixture, "SELECT c FROM w")
        });
        (array, selected, stored)
    });

    // Assert
    let expected = arrays.map(|(array, text)| {
        (
            array,
            text.to_owned(),
            [text.to_owned(), text.to_owned(), text.to_owned()],
        )
    });
    assert_eq!(found, expected);
}

#[test]
fn should_keep_literals_whole_beside_domains_over_sized_types() {
    // Arrange
    let fixture = domain_array_fixture("array-domain-common-types");

    // Act
    let found = DOMAIN_ARRAYS.map(|(_, array, _, _)| {
        text(
            &fixture,
            &format!("SELECT {array}::text FROM domain_values"),
        )
    });
    let expected = DOMAIN_ARRAYS.map(|(_, _, _, expected)| expected.to_owned());

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_insert_select_domain_arrays_with_whole_literals() {
    // Arrange
    let fixture = domain_array_fixture("array-domain-insert-select");

    // Act
    insert_domain_arrays(&fixture);

    // Assert
    assert_stored_domain_arrays(&fixture, "inserted_arrays", "stored");
}

#[test]
fn should_update_domain_arrays_with_whole_literals() {
    // Arrange
    let fixture = domain_array_fixture("array-domain-update");

    // Act
    update_domain_arrays(&fixture);

    // Assert
    assert_stored_domain_arrays(&fixture, "write_targets", "updated");
}

#[test]
fn should_merge_domain_arrays_with_whole_literals() {
    // Arrange
    let fixture = domain_array_fixture("array-domain-merge");

    // Act
    merge_domain_arrays(&fixture);

    // Assert
    assert_stored_domain_arrays(&fixture, "write_targets", "merged");
}

#[test]
fn should_keep_domain_array_literals_whole_in_delete_predicates() {
    // Arrange
    let fixture = domain_array_fixture("array-domain-delete");

    // Act
    let deleted = fixture.rows(
        "DELETE FROM domain_values WHERE \
         target_c <> ALL(ARRAY[c, 'xyz123']) OR \
         target_bits <> ALL(ARRAY[b, B'10110']) OR \
         target_time <> ALL(ARRAY[tm, '01:02:03.456']) OR \
         target_timestamp <> ALL(ARRAY[ts, '2026-01-02 03:04:05.654321']) OR \
         target_timestamptz <> ALL(ARRAY[tz, '2026-01-02 03:04:05.654321+00']) \
         RETURNING id",
    );
    let remaining = text(&fixture, "SELECT count(*)::text FROM domain_values");

    // Assert
    assert!(deleted.is_empty(), "whole literals must prevent deletion");
    assert_eq!(remaining, "1");
}

#[test]
fn should_find_a_whole_literal_in_an_array() {
    // Arrange
    let fixture = lengths("array-literal-search");
    fixture
        .execute(
            "CREATE TABLE sized_delete (id INT PRIMARY KEY, code TEXT, p NUMERIC, \
                  ch TEXT, tm TIME, ts TIMESTAMP, tz TIMESTAMPTZ, bits VARBIT, \
                  dv TEXT, dn NUMERIC)",
        )
        .expect("create the sized type delete matrix");
    fixture
        .execute(
            "INSERT INTO sized_delete VALUES (1, 'long text', 1.23456, 'xyz123', \
                  '01:02:03.456', '2026-01-02 03:04:05.654321', \
                  '2026-01-02 03:04:05.654321+00', B'10110', 'long text', 1.23456)",
        )
        .expect("populate distinct whole literal targets");

    // Act
    let selected = text(
        &fixture,
        "SELECT count(*)::text FROM s WHERE t = ANY(ARRAY[code, 'long text'])",
    );
    for write in [
        "DELETE FROM s WHERE t <> ALL(ARRAY[code, 'long text'])",
        "DELETE FROM w USING s WHERE s.id = w.id AND s.t <> ALL(ARRAY[s.code, 'long text'])",
        "MERGE INTO w USING s ON s.id = w.id \
         WHEN MATCHED AND s.t = ANY(ARRAY[s.code, 'long text']) THEN UPDATE SET c = 'keep' \
         WHEN MATCHED THEN DELETE",
    ] {
        fixture.execute(write).expect("a valid write");
    }
    fixture
        .execute(
            "DELETE FROM sized_delete d USING s WHERE d.id = s.id \
                  AND d.code = ANY(ARRAY[s.code, 'long text']) \
                  AND d.p = ANY(ARRAY[s.p, '1.23456']) \
                  AND d.ch = ANY(ARRAY[s.ch, 'xyz123']) \
                  AND d.tm = ANY(ARRAY[s.tm0, '01:02:03.456']) \
                  AND d.ts = ANY(ARRAY[s.ts3, '2026-01-02 03:04:05.654321']) \
                  AND d.tz = ANY(ARRAY[s.tz0, '2026-01-02 03:04:05.654321+00']) \
                  AND d.bits = ANY(ARRAY[s.bits, '10110']) \
                  AND d.dv = ANY(ARRAY[s.dv, 'long text']) \
                  AND d.dn = ANY(ARRAY[s.dn, '1.23456'])",
        )
        .expect("delete only when each whole literal remains in its array");

    // Assert
    assert_eq!(selected, "1");
    assert_eq!(text(&fixture, "SELECT count(*)::text FROM s"), "1");
    assert_eq!(text(&fixture, "SELECT c FROM w"), "keep");
    assert_eq!(
        text(&fixture, "SELECT count(*)::text FROM sized_delete"),
        "0"
    );
}

#[test]
fn should_give_two_lengths_of_one_type_a_common_type() {
    // Arrange
    let fixture = lengths("array-two-lengths");
    let pairs = [
        (
            "ts",
            "ts3, ts",
            "{\"2026-01-02 03:04:05.123\",\"2026-01-02 03:04:05.123456\"}",
        ),
        ("tm", "tm0, tm", "{03:04:05,03:04:05.123456}"),
        (
            "tz",
            "tz, tz0",
            "{\"2026-01-02 03:04:05.123456+00\",\"2026-01-02 03:04:05+00\"}",
        ),
        ("vb", "bits, vb", "{101,10110}"),
        ("p", "p, 1.23456", "{12.34,1.23456}"),
        ("t", "code, t", "{abc,\"long text\"}"),
        ("ch", "ch, ch2", "{\"ab  \",\"x \"}"),
    ];

    // Act
    let found = pairs.map(|(value, elements, _)| {
        let query = format!(
            "SELECT ARRAY[{elements}]::text || ({value} = ANY(ARRAY[{elements}]))::text FROM s"
        );
        let write = format!(
            "MERGE INTO w USING s ON s.id = w.id AND s.{value} = ANY(ARRAY[{elements}]) \
             WHEN MATCHED THEN UPDATE SET c = '{value}'"
        );
        fixture.execute(&write).expect("a valid write");
        let stored = text(&fixture, "SELECT c FROM w");
        (stored, text(&fixture, &query))
    });

    // Assert
    let expected = pairs.map(|(value, _, array)| (value.to_owned(), format!("{array}true")));
    assert_eq!(found, expected);
}

#[test]
fn should_keep_two_numeric_precisions_in_one_array() {
    // Arrange
    let fixture = lengths("array-two-numeric-precisions");

    // Act
    let array = text(
        &fixture,
        "SELECT ARRAY[1.23::NUMERIC(4,2), 1.23456::NUMERIC(8,5)]::text",
    );
    let contains_full_literal = text(
        &fixture,
        "SELECT (1.23456::NUMERIC(8,5) = ANY(ARRAY[1.23::NUMERIC(4,2), \
         1.23456::NUMERIC(8,5)]))::text",
    );

    // Assert
    assert_eq!(array, "{1.23,1.23456}");
    assert_eq!(contains_full_literal, "true");
}

#[test]
fn should_compare_the_char_elements_of_an_array_without_their_blanks() {
    // Arrange
    let fixture = lengths("array-char-elements");
    let conditions = [
        ("ch = ANY(ARRAY[ch])", "true"),
        ("ch <> ALL(ARRAY[ch, 'x'])", "false"),
        ("'ab' = ANY(ARRAY[ch, 'x'])", "true"),
        ("'ab   ' = ANY(ARRAY[ch])", "true"),
        ("t = ANY(ARRAY[ch])", "false"),
        ("ARRAY[ch, ch2] @> ARRAY[ch]", "true"),
        ("ARRAY[ch] && ARRAY[ch, ch2]", "true"),
        ("ARRAY[ch2] = ARRAY[ch]", "false"),
        ("array_position(ARRAY[ch, 'x'], 'x')", "2"),
        ("array_position(ARRAY[ch2, ch2], ch2)", "1"),
    ];

    // Act
    let found = conditions.map(|(condition, _)| {
        let query = format!("SELECT ({condition})::text FROM s");
        (condition, text(&fixture, &query))
    });
    fixture
        .execute(
            "MERGE INTO w USING s ON s.id = w.id AND s.ch = ANY(ARRAY[s.ch, 'x']) \
             WHEN MATCHED THEN UPDATE SET c = 'm' \
             WHEN NOT MATCHED THEN INSERT (id, c) VALUES (s.id + 100, 'second')",
        )
        .expect("merge by a char value");

    // Assert
    let expected = conditions.map(|(condition, value)| (condition, value.to_owned()));
    assert_eq!(found, expected);
    assert_eq!(text(&fixture, "SELECT string_agg(c, ',') FROM w"), "m");
}

#[test]
fn should_give_bit_strings_or_networks_a_common_type() {
    // Arrange
    let fixture = sql_fixture(
        "array-extended-types",
        &[
            "CREATE TABLE s (bits BIT(3), vb VARBIT, ip INET, cd CIDR)",
            "INSERT INTO s VALUES (B'101', B'1011', '10.0.0.1', '10.0.0.0/8')",
        ],
    );
    let arrays = [
        ("bits, vb", "bit[]", "{101,1011}"),
        ("vb, bits", "bit varying[]", "{1011,101}"),
        ("ip, cd", "inet[]", "{10.0.0.1,10.0.0.0/8}"),
        ("cd, ip", "inet[]", "{10.0.0.0/8,10.0.0.1}"),
    ];

    // Act
    let found = arrays.map(|(elements, _, _)| {
        let first = elements.split(',').next().unwrap_or(elements);
        let queries = [
            format!("SELECT pg_typeof(ARRAY[{elements}])::text FROM s"),
            format!("SELECT ARRAY[{elements}]::text FROM s"),
            format!("SELECT ({first} = ANY(ARRAY[{elements}]))::text FROM s"),
        ];
        (elements, queries.map(|query| text(&fixture, &query)))
    });
    let refused = fixture.error("SELECT ARRAY[bits, ip] FROM s");

    // Assert
    let expected = arrays
        .map(|(elements, kind, array)| (elements, [kind, array, "true"].map(ToOwned::to_owned)));
    assert_eq!(found, expected);
    assert_eq!(refused.sql_state(), "42804", "{refused}");
}

#[test]
fn should_keep_the_length_of_an_array_beside_a_null() {
    // Arrange
    let fixture = lengths("array-null-length");
    let arrays = [
        ("ARRAY[ch, NULL]", "{\"ab  \",NULL}"),
        ("ARRAY[NULL, ch]", "{NULL,\"ab  \"}"),
        ("ARRAY[ch, 'abcd']", "{\"ab  \",abcd}"),
        ("ARRAY[ARRAY[ch, NULL]]", "{{\"ab  \",NULL}}"),
        ("ARRAY[bits, NULL]", "{101,NULL}"),
        ("ARRAY[NULL, bits]", "{NULL,101}"),
        ("ARRAY[bits, '011']", "{101,011}"),
        ("coalesce(ARRAY[ch, NULL], ARRAY[ch])", "{\"ab  \",NULL}"),
        (
            "CASE WHEN id = 1 THEN ARRAY[ch, NULL] END",
            "{\"ab  \",NULL}",
        ),
    ];

    // Act
    let mut found = Vec::new();
    for (index, (array, _)) in arrays.iter().enumerate() {
        let statements = [
            format!("CREATE TABLE made{index} AS SELECT id, {array} AS v FROM s"),
            format!("CREATE TABLE bare{index} AS SELECT id, {array} AS v FROM s WITH NO DATA"),
            format!("INSERT INTO bare{index} SELECT id, {array} FROM s"),
        ];
        for sql in &statements {
            fixture
                .execute(sql)
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        found.push((
            *array,
            [
                text(&fixture, &format!("SELECT ({array})::text FROM s")),
                text(&fixture, &format!("SELECT v::text FROM made{index}")),
                text(&fixture, &format!("SELECT v::text FROM bare{index}")),
            ],
        ));
    }

    // Assert
    let expected = arrays.map(|(array, value)| (array, [(); 3].map(|()| value.to_owned())));
    assert_eq!(found, expected);
}

#[test]
fn should_refresh_a_materialized_view_of_char_arrays() {
    // Arrange
    let fixture = lengths("array-null-view");
    let stored = |fixture: &SqlFixture| text(fixture, "SELECT v::text FROM kept");

    // Act
    for sql in [
        "CREATE MATERIALIZED VIEW kept AS SELECT id, ARRAY[ch, NULL, 'abcd'] AS v FROM s",
        "UPDATE s SET ch = 'xyz'",
    ] {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let created = stored(&fixture);
    let refresh = fixture.execute("REFRESH MATERIALIZED VIEW kept");
    let refreshed = stored(&fixture);

    // Assert
    assert_eq!(created, "{\"ab  \",NULL,abcd}");
    assert_eq!(refresh.err().map(|error| error.to_string()), None);
    assert_eq!(refreshed, "{\"xyz \",NULL,abcd}");
}

#[test]
fn should_search_an_array_of_char_for_a_text_without_its_blanks() {
    // Arrange
    let fixture = sql_fixture(
        "array-char-search",
        &[
            "CREATE TABLE f_k (n INT PRIMARY KEY, ca CHAR(3)[], t TEXT, hit TEXT)",
            "INSERT INTO f_k VALUES (1, '{a,b,a}', 'a  ', '-'), (2, '{a,b}', 'b', '-'), \
             (3, '{a,b}', 'c', '-')",
        ],
    );

    // Act
    let positions = fixture.rows(
        "SELECT array_position(ca, t)::text, array_positions(ca, t)::text, ARRAY[n]::text \
         FROM f_k ORDER BY n",
    );
    fixture
        .execute(
            "UPDATE f_k SET hit = CASE WHEN array_position(ca, t) > 0 THEN 'yes' ELSE 'no' END \
             RETURNING ARRAY[n] AS x",
        )
        .expect("record the hits");
    let hits = text(&fixture, "SELECT string_agg(hit, ',' ORDER BY n) FROM f_k");
    fixture
        .execute("DELETE FROM f_k WHERE array_position(ca, t) = 1 AND n = ANY(ARRAY[1, 2, 3])")
        .expect("delete the first");
    let kept = text(
        &fixture,
        "SELECT string_agg(n::text, ',' ORDER BY n) FROM f_k",
    );

    // Assert
    let cell = |value: &str| Value::String(value.to_owned());
    assert_eq!(
        positions,
        [
            vec![cell("1"), cell("{1,3}"), cell("{1}")],
            vec![cell("2"), cell("{2}"), cell("{2}")],
            vec![Value::Null, cell("{}"), cell("{3}")],
        ]
    );
    assert_eq!(hits, "yes,yes,no");
    assert_eq!(kept, "2,3");
}

#[test]
fn should_not_pad_the_elements_of_an_array_literal() {
    // Arrange
    let fixture = sql_fixture(
        "array-literal-length",
        &[
            "CREATE TABLE z (n INT, ca CHAR(5)[], b6 BIT(6)[])",
            "INSERT INTO z VALUES (1, '{ab,cd}', '{110011}')",
            "CREATE TABLE zt (n INT PRIMARY KEY, tx TEXT)",
        ],
    );

    // Act
    fixture
        .execute("INSERT INTO zt SELECT 1, ARRAY[ca, '{x,y}'] FROM z")
        .expect("store the text of an array");
    let stored = text(&fixture, "SELECT tx FROM zt");
    let bits = text(&fixture, "SELECT ARRAY[b6, '{1010}']::text FROM z");

    // Assert
    assert_eq!(stored, "{{\"ab   \",\"cd   \"},{x,y}}");
    assert_eq!(bits, "{{110011},{1010}}");
}

#[test]
fn should_create_a_table_of_char_or_bit_values_without_a_length() {
    // Arrange
    let fixture = lengths("array-created-table");
    let columns = [
        ("(ARRAY[ch, 'a'])[1]", "v", "ab"),
        ("ARRAY[ch, 'a']", "v[1]", "ab"),
        ("ARRAY[ch, 'a']", "v[2]", "a"),
        ("ARRAY[ch, 'abcdef']", "v[2]", "abcdef"),
        ("ARRAY[bits, '11']", "v", "{101,11}"),
    ];

    // Act
    let found = columns.map(|(value, read, _)| {
        let create = format!("CREATE TABLE made AS SELECT {value} AS v FROM s");
        let created = fixture
            .execute(&create)
            .err()
            .map(|error| error.to_string());
        let read_back = match &created {
            None => text(&fixture, &format!("SELECT ({read})::text FROM made")),
            Some(error) => error.clone(),
        };
        if created.is_none() {
            fixture.execute("DROP TABLE made").expect("drop the table");
        }
        (value, read, read_back)
    });

    // Assert
    let expected = columns.map(|(value, read, stored)| (value, read, stored.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_keep_the_length_of_a_char_column_in_a_created_table() {
    // Arrange
    let fixture = sql_fixture(
        "char-created-table",
        &[
            "CREATE TABLE one (c CHAR, cs CHAR[], b BIT, c3 CHAR(3))",
            "INSERT INTO one VALUES ('a', '{a,b}', B'1', 'ab')",
            "CREATE TABLE copied AS SELECT * FROM one",
        ],
    );
    let writes = [
        "INSERT INTO copied (c) VALUES ('xy')",
        "INSERT INTO copied (cs) VALUES ('{xy}')",
        "INSERT INTO copied (b) VALUES (B'10')",
        "INSERT INTO copied (c3) VALUES ('abcd')",
    ];

    // Act
    let refused = writes.map(|write| (write, fixture.error(write).sql_state().to_owned()));

    // Assert
    let states = ["22001", "22001", "22026", "22001"];
    let expected: [_; 4] = std::array::from_fn(|index| (writes[index], states[index].to_owned()));
    assert_eq!(refused, expected);
}

#[test]
fn should_refresh_a_materialized_view_of_char_arrays_with_a_short_literal() {
    // Arrange
    let fixture = lengths("array-literal-view");
    let read = "SELECT v[1]::text || ',' || v[2]::text FROM kept";

    // Act
    let created = fixture
        .execute("CREATE MATERIALIZED VIEW kept AS SELECT id, ARRAY[ch, 'a'] AS v FROM s")
        .map(|_| text(&fixture, read))
        .map_err(|error| error.to_string());
    fixture
        .execute("UPDATE s SET ch = 'xyz'")
        .expect("change the source");
    let refreshed = fixture
        .execute("REFRESH MATERIALIZED VIEW kept")
        .map(|_| text(&fixture, read))
        .map_err(|error| error.to_string());

    // Assert
    assert_eq!(created, Ok("ab,a".to_owned()));
    assert_eq!(refreshed, Ok("xyz,a".to_owned()));
}

#[test]
fn should_find_a_char_value_of_a_created_table_or_view_without_its_blanks() {
    // Arrange
    let fixture = sql_fixture(
        "char-created-search",
        &[
            "CREATE TABLE s (n INT PRIMARY KEY, c3 CHAR(3))",
            "INSERT INTO s VALUES (1, 'ab'), (2, 'a')",
            "CREATE TABLE made AS SELECT n, (ARRAY[c3, 'a'])[1] AS v FROM s",
            "CREATE MATERIALIZED VIEW seen AS SELECT n, (ARRAY[c3, 'a'])[1] AS v FROM s",
            "REFRESH MATERIALIZED VIEW seen",
        ],
    );
    let joined = "{r} r JOIN s ON s.c3 = r.v";
    let reads = [
        (
            "SELECT string_agg(n::text, ',') FROM {r} WHERE v = 'ab'",
            "1",
        ),
        ("SELECT length(v)::text FROM {r} WHERE n = 1", "2"),
    ];

    // Act
    let found = ["made", "seen"].map(|relation| {
        let read = reads.map(|(query, _)| text(&fixture, &query.replace("{r}", relation)));
        let joined = joined.replace("{r}", relation);
        let pairs = format!("SELECT string_agg(s.n::text, ',' ORDER BY s.n) FROM {joined}");
        (relation, read, text(&fixture, &pairs))
    });

    // Assert
    let expected = ["made", "seen"].map(|relation| {
        (
            relation,
            reads.map(|(_, value)| value.to_owned()),
            "1,2".to_owned(),
        )
    });
    assert_eq!(found, expected);
}
