//! Parameter types of built-in functions (#2470), of catalog columns (#2514)
//! and binary array parameters (#2471).

use crate::support_pgwire as wire;
use crate::support_sql_script::{sql, Database};
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

const BOOL: i32 = 16;
const BYTEA: i32 = 17;
const NAME: i32 = 19;
const INT8: i32 = 20;
const INT2: i32 = 21;
const INT4: i32 = 23;
const TEXT: i32 = 25;
const OID: i32 = 26;
const FLOAT8: i32 = 701;
const INTERVAL: i32 = 1186;
const REGCLASS: i32 = 2205;
const JSONB: i32 = 3802;

/// The parameter types and the columns that describe a statement, or the
/// SQLSTATE that refuses it.
type Description = Result<(Vec<i32>, Vec<(String, i32)>), String>;

async fn describe(session: &mut WireSession, sql: &str) -> Description {
    let frames = session
        .exchange(vec![
            wire::parse_frame("", sql),
            wire::describe_statement_frame(""),
            wire::sync_frame(),
        ])
        .await;
    if let Some(code) = wire::error_code(&frames) {
        return Err(code);
    }
    let parameters = frames
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map_or_else(Vec::new, |(_, payload)| {
            wire::parse_parameter_description(payload)
        });
    let columns =
        frames
            .iter()
            .find(|(tag, _)| *tag == b'T')
            .map_or_else(Vec::new, |(_, payload)| {
                wire::parse_row_description(payload)
                    .into_iter()
                    .map(|column| (column.name, column.type_oid))
                    .collect()
            });

    Ok((parameters, columns))
}

/// Built-in calls with the parameter types that `PostgreSQL` 19 gives them.
const SIGNATURES: &[(&str, &[i32])] = &[
    ("upper($1)", &[TEXT]),
    ("lower($1)", &[TEXT]),
    ("length($1)", &[TEXT]),
    ("char_length($1)", &[TEXT]),
    ("octet_length($1)", &[TEXT]),
    ("bit_length($1)", &[TEXT]),
    ("md5($1)", &[TEXT]),
    ("ascii($1)", &[TEXT]),
    ("chr($1)", &[INT4]),
    ("reverse($1)", &[TEXT]),
    ("initcap($1)", &[TEXT]),
    ("btrim($1)", &[TEXT]),
    ("ltrim($1)", &[TEXT]),
    ("rtrim($1)", &[TEXT]),
    ("repeat($1, $2)", &[TEXT, INT4]),
    ("replace($1, $2, $3)", &[TEXT, TEXT, TEXT]),
    ("translate($1, $2, $3)", &[TEXT, TEXT, TEXT]),
    ("split_part($1, $2, $3)", &[TEXT, TEXT, INT4]),
    ("strpos($1, $2)", &[TEXT, TEXT]),
    ("starts_with($1, $2)", &[TEXT, TEXT]),
    ("left($1, $2)", &[TEXT, INT4]),
    ("right($1, $2)", &[TEXT, INT4]),
    ("lpad($1, $2)", &[TEXT, INT4]),
    ("rpad($1, $2, $3)", &[TEXT, INT4, TEXT]),
    ("regexp_replace($1, $2, $3)", &[TEXT, TEXT, TEXT]),
    ("abs($1)", &[FLOAT8]),
    ("sqrt($1)", &[FLOAT8]),
    ("cbrt($1)", &[FLOAT8]),
    ("ceil($1)", &[FLOAT8]),
    ("floor($1)", &[FLOAT8]),
    ("round($1)", &[FLOAT8]),
    ("sign($1)", &[FLOAT8]),
    ("exp($1)", &[FLOAT8]),
    ("ln($1)", &[FLOAT8]),
    ("log($1)", &[FLOAT8]),
    ("sin($1)", &[FLOAT8]),
    ("cos($1)", &[FLOAT8]),
    ("degrees($1)", &[FLOAT8]),
    ("radians($1)", &[FLOAT8]),
    ("power($1, $2)", &[FLOAT8, FLOAT8]),
    (
        "width_bucket($1, $2, $3, $4)",
        &[FLOAT8, FLOAT8, FLOAT8, INT4],
    ),
    ("make_date($1, $2, $3)", &[INT4, INT4, INT4]),
    (
        "make_timestamp($1, $2, $3, $4, $5, $6)",
        &[INT4, INT4, INT4, INT4, INT4, FLOAT8],
    ),
    ("to_date($1, $2)", &[TEXT, TEXT]),
    ("to_number($1, $2)", &[TEXT, TEXT]),
    ("to_timestamp($1)", &[FLOAT8]),
    ("to_timestamp($1, $2)", &[TEXT, TEXT]),
    ("date_trunc($1, now())", &[TEXT]),
    ("date_part($1, now())", &[TEXT]),
    ("justify_days($1)", &[INTERVAL]),
    ("string_to_array($1, $2)", &[TEXT, TEXT]),
    ("array_to_string(ARRAY['a'], $1)", &[TEXT]),
    ("encode($1, $2)", &[BYTEA, TEXT]),
    ("decode($1, $2)", &[TEXT, TEXT]),
    ("jsonb_typeof($1)", &[JSONB]),
    ("jsonb_array_length($1)", &[JSONB]),
    ("quote_ident($1)", &[TEXT]),
    ("current_setting($1)", &[TEXT]),
    ("set_config($1, $2, $3)", &[TEXT, TEXT, BOOL]),
    ("nextval($1)", &[REGCLASS]),
    ("pg_get_serial_sequence($1, $2)", &[TEXT, TEXT]),
    ("has_table_privilege($1, $2, $3)", &[NAME, TEXT, TEXT]),
];

/// Refs #2470.
#[test]
fn should_type_the_parameters_of_every_listed_built_in_function() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;

        // Act
        let mut described = Vec::new();
        for (call, _) in SIGNATURES {
            let answer = describe(&mut session, &format!("SELECT {call}")).await;
            described.push((*call, answer.map(|(parameters, _)| parameters)));
        }

        // Assert
        let wrong = described
            .into_iter()
            .zip(SIGNATURES)
            .filter(|((_, types), (_, expected))| types.as_deref() != Ok(*expected))
            .map(|(answer, _)| answer)
            .collect::<Vec<_>>();
        assert!(wrong.is_empty(), "{wrong:?}");
    });
}

const CATALOG_VIEWS: &str = "information_schema.columns information_schema.key_column_usage \
    information_schema.pg_edge_table_components \
    information_schema.pg_element_table_key_columns \
    information_schema.pg_element_table_labels \
    information_schema.pg_element_table_properties information_schema.pg_element_tables \
    information_schema.pg_label_properties information_schema.property_graphs \
    information_schema.referential_constraints information_schema.schemata \
    information_schema.sequences information_schema.table_constraints \
    information_schema.tables information_schema.views pg_catalog.pg_am pg_catalog.pg_amop \
    pg_catalog.pg_attrdef pg_catalog.pg_attribute pg_catalog.pg_auth_members \
    pg_catalog.pg_available_extensions pg_catalog.pg_class pg_catalog.pg_collation \
    pg_catalog.pg_constraint pg_catalog.pg_conversion pg_catalog.pg_cursors \
    pg_catalog.pg_database pg_catalog.pg_db_role_setting pg_catalog.pg_default_acl \
    pg_catalog.pg_depend pg_catalog.pg_description pg_catalog.pg_enum \
    pg_catalog.pg_event_trigger pg_catalog.pg_extension \
    pg_catalog.pg_foreign_data_wrapper pg_catalog.pg_foreign_server \
    pg_catalog.pg_foreign_table pg_catalog.pg_index pg_catalog.pg_indexes \
    pg_catalog.pg_inherits pg_catalog.pg_init_privs pg_catalog.pg_language \
    pg_catalog.pg_largeobject pg_catalog.pg_largeobject_metadata pg_catalog.pg_matviews \
    pg_catalog.pg_namespace pg_catalog.pg_opclass pg_catalog.pg_operator \
    pg_catalog.pg_opfamily pg_catalog.pg_parameter_acl pg_catalog.pg_partitioned_table \
    pg_catalog.pg_policy pg_catalog.pg_prepared_statements pg_catalog.pg_proc \
    pg_catalog.pg_publication pg_catalog.pg_publication_namespace \
    pg_catalog.pg_publication_rel pg_catalog.pg_range pg_catalog.pg_replication_origin \
    pg_catalog.pg_roles pg_catalog.pg_seclabel pg_catalog.pg_sequence \
    pg_catalog.pg_sequences pg_catalog.pg_settings pg_catalog.pg_shdepend \
    pg_catalog.pg_shdescription pg_catalog.pg_shseclabel pg_catalog.pg_statistic_ext \
    pg_catalog.pg_subscription pg_catalog.pg_subscription_rel pg_catalog.pg_tables \
    pg_catalog.pg_tablespace pg_catalog.pg_timezone_names pg_catalog.pg_transform \
    pg_catalog.pg_trigger pg_catalog.pg_type pg_catalog.pg_user_mapping pg_catalog.pg_views";

/// Refs #2514. Each parameter takes the type that Cassie describes for the
/// column, for the column types whose `=` takes its own type.
#[test]
fn should_type_a_parameter_beside_every_catalog_column() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        let comparable = [BOOL, NAME, INT8, INT2, INT4, TEXT, OID];

        // Act
        let mut compared = 0_usize;
        let mut wrong = Vec::new();
        for view in CATALOG_VIEWS.split_whitespace() {
            let columns = match describe(&mut session, &format!("SELECT * FROM {view}")).await {
                Ok((_, columns)) => columns,
                Err(code) => {
                    wrong.push(format!("{view}: {code}"));
                    continue;
                }
            };
            for (column, data_type) in columns {
                if !comparable.contains(&data_type) {
                    continue;
                }
                compared += 1;
                let statement = format!("SELECT 1 FROM {view} WHERE \"{column}\" = $1");
                let types = describe(&mut session, &statement)
                    .await
                    .map(|(parameters, _)| parameters);
                if types != Ok(vec![data_type]) {
                    wrong.push(format!("{view}.{column}: {types:?}, not {data_type}"));
                }
            }
        }

        // Assert
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(compared > 100, "only {compared} columns were compared");
    });
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

/// A one-dimensional array in the binary format, `None` standing for NULL.
fn binary_array(element_oid: i32, elements: &[Option<&[u8]>]) -> Vec<u8> {
    let count = i32::try_from(elements.len()).expect("count");
    let has_null = i32::from(elements.iter().any(Option::is_none));
    let mut value = Vec::new();
    for word in [i32::from(count > 0), has_null, element_oid] {
        value.extend_from_slice(&word.to_be_bytes());
    }
    if count == 0 {
        return value;
    }
    value.extend_from_slice(&count.to_be_bytes());
    value.extend_from_slice(&1_i32.to_be_bytes());
    for element in elements {
        match element {
            Some(element) => {
                let length = i32::try_from(element.len()).expect("length");
                value.extend_from_slice(&length.to_be_bytes());
                value.extend_from_slice(element);
            }
            None => value.extend_from_slice(&(-1_i32).to_be_bytes()),
        }
    }
    value
}

/// Type name, array OID, element OID, element bytes as `array_send` writes
/// them, and the text of the array that holds the element and a NULL.
const ELEMENTS: [(&str, i32, i32, &str, &str); 19] = [
    ("bool", 1000, 16, "01", "{t,NULL}"),
    ("bytea", 1001, 17, "01ff", r#"{"\\x01ff",NULL}"#),
    ("int2", 1005, 21, "0007", "{7,NULL}"),
    ("int4", 1007, 23, "00000007", "{7,NULL}"),
    ("int8", 1016, 20, "0000000000000007", "{7,NULL}"),
    ("text", 1009, 25, "6162", "{ab,NULL}"),
    ("varchar", 1015, 1043, "6162", "{ab,NULL}"),
    ("float4", 1021, 700, "3fc00000", "{1.5,NULL}"),
    ("float8", 1022, 701, "3ff8000000000000", "{1.5,NULL}"),
    (
        "uuid",
        2951,
        2950,
        "00000000000000000000000000000001",
        "{00000000-0000-0000-0000-000000000001,NULL}",
    ),
    (
        "numeric",
        1231,
        1700,
        "000200000000000100011388",
        "{1.5,NULL}",
    ),
    ("date", 1182, 1082, "0000223f", "{2024-01-02,NULL}"),
    ("time", 1183, 1083, "0000000861c46800", "{10:00:00,NULL}"),
    (
        "timestamp",
        1115,
        1114,
        "0002b0e9f2c0a000",
        r#"{"2024-01-02 00:00:00",NULL}"#,
    ),
    (
        "timestamptz",
        1185,
        1184,
        "0002b0e9f2c0a000",
        r#"{"2024-01-02 00:00:00+00",NULL}"#,
    ),
    (
        "timetz",
        1270,
        1266,
        "0000000861c4680000000000",
        "{10:00:00+00,NULL}",
    ),
    (
        "interval",
        1187,
        1186,
        "00000000000000000000000100000000",
        r#"{"1 day",NULL}"#,
    ),
    ("json", 199, 114, "7b2261223a317d", r#"{"{\"a\":1}",NULL}"#),
    (
        "jsonb",
        3807,
        3802,
        "017b2261223a20317d",
        r#"{"{\"a\": 1}",NULL}"#,
    ),
];

/// Refs #2471.
#[test]
fn should_accept_every_array_element_type_in_binary() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = ELEMENTS.map(|(name, array_oid, element_oid, element, text)| {
        let element = bytes(element);
        let value = binary_array(element_oid, &[Some(&element), None]);
        sql(&format!("SELECT $1::{name}[]"))
            .declare(&[array_oid])
            .bind_binary(&[&value])
            .returns(&[text])
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2471.
#[test]
fn should_accept_binary_date_as_well_as_time_arrays_of_every_size() {
    // Arrange
    let mut database = Database::with(&[]);
    let kinds = [
        ("date", 1182, 1082, "0000223f", "2024-01-02"),
        ("time", 1183, 1083, "0000000861c46800", "10:00:00"),
        (
            "timestamp",
            1115,
            1114,
            "0002b0e9f2c0a000",
            "\"2024-01-02 00:00:00\"",
        ),
    ];
    let mut script = Vec::new();
    for (name, array_oid, element_oid, element, text) in kinds {
        let element = bytes(element);
        for count in [0, 1, 10_000] {
            let value = binary_array(element_oid, &vec![Some(element.as_slice()); count]);
            let literal = vec![text; count].join(",");
            script.push(
                sql(&format!("SELECT $1 = '{{{literal}}}'::{name}[]"))
                    .declare(&[array_oid])
                    .bind_binary(&[&value])
                    .returns(&["t"]),
            );
        }
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
