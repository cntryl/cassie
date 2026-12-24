//! Undeclared parameters beside a column of every type a column can have. The expected parameter
//! types are those PostgreSQL 18.6 reports.

use crate::support_wire_sessions::{with_wire_fixture, WireSession};
use cassie::types::builtin::{BuiltinKind, BUILTIN_TYPES};
use cassie::types::extended::ExtendedType;
use cassie::types::ObjectIdKind;

/// A column of one type and two of its values, `low` ordering before `high`.
struct Column {
    declared: String,
    low: &'static str,
    high: &'static str,
    /// The type of a value of the column, which a value list and a write take.
    stored: i32,
    /// The type a comparison takes.
    compared: i32,
    /// The type `= ANY` takes.
    array: i32,
    /// Whether a list of parameters is typed. A list beside a `reg*` column holds names, which
    /// are not resolved from a parameter.
    listed: bool,
}

fn column(declared: &str, values: [&'static str; 2], stored: i32, array: i32) -> Column {
    Column {
        declared: declared.to_owned(),
        low: values[0],
        high: values[1],
        stored,
        compared: stored,
        array,
        listed: true,
    }
}

/// The column of a built-in type, or `None` when no column has it or PostgreSQL cannot compare
/// it. The matches have no catch-all arm, so that a new type cannot be left out.
fn column_of(kind: BuiltinKind) -> Option<Column> {
    let column = match kind {
        // PostgreSQL has no comparison for `json`; `jsonpath` is not a column type.
        BuiltinKind::Unknown | BuiltinKind::Json | BuiltinKind::JsonPath => return None,
        BuiltinKind::Bool => column("boolean", ["false", "true"], 16, 1000),
        BuiltinKind::Int2 => column("smallint", ["1", "2"], 21, 1005),
        BuiltinKind::Int4 => column("int", ["1", "2"], 23, 1007),
        BuiltinKind::Int8 => column("bigint", ["1", "2"], 20, 1016),
        BuiltinKind::Float8 => column("double precision", ["1.5", "2.5"], 701, 1022),
        BuiltinKind::Name => column("name", ["a", "b"], 19, 1003),
        BuiltinKind::Text => column("text", ["a", "b"], 25, 1009),
        BuiltinKind::Bpchar => column("char(3)", ["a", "b"], 1042, 1014),
        BuiltinKind::Varchar => Column {
            compared: 25,
            ..column("varchar(5)", ["a", "b"], 1043, 1009)
        },
        BuiltinKind::Bytea => column("bytea", ["\\x01", "\\x02"], 17, 1001),
        BuiltinKind::Uuid => column(
            "uuid",
            [
                "00000000-0000-0000-0000-000000000001",
                "00000000-0000-0000-0000-000000000002",
            ],
            2950,
            2951,
        ),
        BuiltinKind::Date => column("date", ["2024-01-01", "2024-02-01"], 1082, 1182),
        BuiltinKind::Time => column("time", ["01:00:00", "02:00:00"], 1083, 1183),
        BuiltinKind::Timestamp => column(
            "timestamp",
            ["2024-01-01 00:00:00", "2024-02-01 00:00:00"],
            1114,
            1115,
        ),
        BuiltinKind::Jsonb => column("jsonb", ["{\"a\": 1}", "{\"a\": 2}"], 3802, 3807),
        BuiltinKind::ObjectId(kind) => object_id_column(kind),
        BuiltinKind::Extended(kind) => return extended_column(kind),
    };
    Some(column)
}

fn object_id_column(kind: ObjectIdKind) -> Column {
    let (declared, stored) = match kind {
        ObjectIdKind::Oid => ("oid", 26),
        ObjectIdKind::RegProc => ("regproc", 24),
        ObjectIdKind::RegProcedure => ("regprocedure", 2202),
        ObjectIdKind::RegOper => ("regoper", 2203),
        ObjectIdKind::RegOperator => ("regoperator", 2204),
        ObjectIdKind::RegClass => ("regclass", 2205),
        ObjectIdKind::RegType => ("regtype", 2206),
        ObjectIdKind::RegConfig => ("regconfig", 3734),
        ObjectIdKind::RegDictionary => ("regdictionary", 3769),
        ObjectIdKind::RegNamespace => ("regnamespace", 4089),
        ObjectIdKind::RegRole => ("regrole", 4096),
        ObjectIdKind::RegCollation => ("regcollation", 4191),
    };
    Column {
        compared: 26,
        listed: stored == 26,
        ..column(declared, ["100000", "100001"], stored, 1028)
    }
}

fn extended_column(kind: ExtendedType) -> Option<Column> {
    let column = match kind {
        // Columns of these declare the built-in types above.
        ExtendedType::Date | ExtendedType::Time { .. } | ExtendedType::Timestamp { .. } => {
            return None
        }
        ExtendedType::Real => column("real", ["1.5", "2.5"], 700, 1021),
        ExtendedType::Numeric(_) => column("numeric(8,2)", ["1.50", "2.50"], 1700, 1231),
        ExtendedType::Inet => column("inet", ["10.0.0.1", "10.0.0.2"], 869, 1041),
        ExtendedType::Cidr => Column {
            compared: 869,
            ..column("cidr", ["10.0.0.0/24", "10.0.1.0/24"], 650, 1041)
        },
        ExtendedType::Macaddr => column(
            "macaddr",
            ["08:00:2b:01:02:01", "08:00:2b:01:02:02"],
            829,
            1040,
        ),
        ExtendedType::Macaddr8 => column(
            "macaddr8",
            ["08:00:2b:01:02:03:04:01", "08:00:2b:01:02:03:04:02"],
            774,
            775,
        ),
        ExtendedType::PgLsn => column("pg_lsn", ["0/1", "0/2"], 3220, 3221),
        ExtendedType::Bit { .. } => column("bit(3)", ["001", "010"], 1560, 1561),
        ExtendedType::VarBit { .. } => column("varbit", ["001", "010"], 1562, 1563),
        ExtendedType::TimeTz { .. } => column("timetz", ["01:00:00+00", "02:00:00+00"], 1266, 1270),
        ExtendedType::TimestampTz { .. } => column(
            "timestamptz",
            ["2024-01-01 00:00:00+00", "2024-02-01 00:00:00+00"],
            1184,
            1185,
        ),
        ExtendedType::Interval { .. } => column("interval", ["1 day", "1 week"], 1186, 1187),
    };
    Some(column)
}

/// Every column type: the built-in ones, then domains, an enum and arrays.
fn columns() -> Vec<Column> {
    let mut columns = BUILTIN_TYPES
        .iter()
        .filter_map(|builtin| column_of(builtin.kind))
        .collect::<Vec<_>>();
    columns.push(column(
        "moment",
        ["2024-01-01 00:00:00+00", "2024-02-01 00:00:00+00"],
        1184,
        1185,
    ));
    columns.push(Column {
        compared: 25,
        ..column("label", ["a", "b"], 1043, 1009)
    });
    columns
}

/// Creates one table per column, holding `low` as row 1 and `high` as row 2.
async fn create(session: &mut WireSession, columns: &[Column]) {
    session.rows("CREATE DOMAIN moment AS timestamptz").await;
    session.rows("CREATE DOMAIN label AS varchar(5)").await;
    for (number, column) in columns.iter().enumerate() {
        let Column {
            declared,
            low,
            high,
            ..
        } = column;
        session
            .rows(&format!(
                "CREATE TABLE t{number} (id INT PRIMARY KEY, v {declared})"
            ))
            .await;
        for (id, value) in [(1, low), (2, high)] {
            let value = value.replace('\'', "''");
            session
                .rows(&format!(
                    "INSERT INTO t{number} VALUES ({id}, '{value}'::{declared})"
                ))
                .await;
        }
    }
}

fn array(values: &[&str]) -> String {
    let elements = values
        .iter()
        .map(|value| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect::<Vec<_>>();
    format!("{{{}}}", elements.join(","))
}

/// A predicate, the parameters it binds, the types expected for them and the matched row.
type Predicate<'a> = (&'a str, &'a [&'a str], &'a [i32], &'a str);

/// A predicate over `v`, the parameters it binds, the types expected for them and the rows.
struct Form {
    predicate: &'static str,
    parameters: Vec<String>,
    types: Vec<i32>,
    ids: &'static [&'static str],
}

fn forms(column: &Column) -> Vec<Form> {
    let low = column.low.to_owned();
    let high = column.high.to_owned();
    let with = |predicate, parameters: &[&String], oid, ids| Form {
        predicate,
        parameters: parameters.iter().map(|value| (*value).clone()).collect(),
        types: vec![oid; parameters.len()],
        ids,
    };
    let compared = column.compared;
    let both = array(&[column.low, column.high]);
    let one = array(&[column.high]);
    let mut forms = vec![
        with("v = $1", &[&high], compared, &["2"]),
        with("$1 = v", &[&high], compared, &["2"]),
        with("v <> $1", &[&high], compared, &["1"]),
        with("v < $1", &[&high], compared, &["1"]),
        with("v <= $1", &[&low], compared, &["1"]),
        with("v > $1", &[&low], compared, &["2"]),
        with("v >= $1", &[&high], compared, &["2"]),
        with("v BETWEEN $1 AND $2", &[&low, &high], compared, &["1", "2"]),
        with("v IN ($1)", &[&high], compared, &["2"]),
        with("v = ANY ($1)", &[&both], column.array, &["1", "2"]),
        with("v <> ALL ($1)", &[&one], column.array, &["1"]),
    ];
    if column.listed {
        forms.push(with(
            "v IN ($1, $2)",
            &[&low, &high],
            column.stored,
            &["1", "2"],
        ));
    }
    forms
}

/// The statement, the described parameter types and the returned ids.
type Outcome = (String, Vec<i32>, Vec<String>);

/// Runs `sql` with no declared types and gives the actual and the expected outcome.
async fn outcome(
    session: &mut WireSession,
    sql: &str,
    parameters: &[String],
    types: &[i32],
    ids: &[&str],
) -> (Outcome, Outcome) {
    let parameters = parameters.iter().map(String::as_str).collect::<Vec<_>>();
    let (described, rows) = session.described_rows(sql, &[], &parameters).await;
    let mut actual = rows
        .into_iter()
        .map(|row| row[0].clone().expect("an id"))
        .collect::<Vec<_>>();
    actual.sort();
    let case = format!("{sql} {parameters:?}");
    let expected = ids.iter().map(|id| (*id).to_owned()).collect();
    (
        (case.clone(), described, actual),
        (case, types.to_vec(), expected),
    )
}

fn assert_outcomes(outcomes: Vec<(Outcome, Outcome)>) {
    for (actual, expected) in outcomes {
        assert_eq!(actual, expected);
    }
}

#[test]
fn should_type_a_parameter_compared_with_a_column_in_a_query() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let columns = columns();
        create(&mut session, &columns).await;

        // Act
        let mut outcomes = Vec::new();
        for (number, column) in columns.iter().enumerate() {
            for form in forms(column) {
                let sql = format!("SELECT id FROM t{number} WHERE {}", form.predicate);
                outcomes.push(
                    outcome(&mut session, &sql, &form.parameters, &form.types, form.ids).await,
                );
            }
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_type_a_parameter_compared_with_a_column_in_a_join() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let columns = columns();
        create(&mut session, &columns).await;

        // Act
        let mut outcomes = Vec::new();
        for (number, column) in columns.iter().enumerate() {
            let sql = format!(
                "SELECT a.id FROM t{number} a JOIN t{number} b ON b.id = a.id AND b.v = $1"
            );

            outcomes.push(
                outcome(
                    &mut session,
                    &sql,
                    &[column.high.to_owned()],
                    &[column.compared],
                    &["2"],
                )
                .await,
            );
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_type_a_parameter_compared_with_a_column_in_a_write() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let columns = columns();
        create(&mut session, &columns).await;

        // Act
        let mut outcomes = Vec::new();
        for (number, column) in columns.iter().enumerate() {
            for form in forms(column) {
                let sql = format!(
                    "UPDATE t{number} SET id = id WHERE {} RETURNING id",
                    form.predicate
                );
                outcomes.push(
                    outcome(&mut session, &sql, &form.parameters, &form.types, form.ids).await,
                );
            }
            let delete = format!("DELETE FROM t{number} WHERE v = $1 RETURNING id");
            outcomes.push(
                outcome(
                    &mut session,
                    &delete,
                    &[column.high.to_owned()],
                    &[column.compared],
                    &["2"],
                )
                .await,
            );
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_store_a_parameter_written_to_a_column() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let columns = columns()
            .into_iter()
            // PostgreSQL reports a domain's own identity here, which is allocated per database.
            .filter(|column| !matches!(column.declared.as_str(), "moment" | "label"))
            .collect::<Vec<_>>();
        create(&mut session, &columns).await;

        // Act
        let mut outcomes = Vec::new();
        for (number, column) in columns.iter().enumerate() {
            let writes = [
                (
                    format!("INSERT INTO t{number} VALUES (3, $1) RETURNING id"),
                    column.high,
                    "3",
                ),
                (
                    format!("UPDATE t{number} SET v = $1 WHERE id = 1 RETURNING id"),
                    column.high,
                    "1",
                ),
                (
                    format!(
                        "INSERT INTO t{number} VALUES (2, NULL) \
                         ON CONFLICT (id) DO UPDATE SET v = $1 RETURNING id"
                    ),
                    column.low,
                    "2",
                ),
            ];

            for (sql, value, id) in writes {
                outcomes.push(
                    outcome(
                        &mut session,
                        &sql,
                        &[value.to_owned()],
                        &[column.stored],
                        &[id],
                    )
                    .await,
                );
            }
            let read = format!("SELECT id FROM t{number} WHERE v = $1");
            outcomes.push(
                outcome(
                    &mut session,
                    &read,
                    &[column.high.to_owned()],
                    &[column.compared],
                    &["1", "3"],
                )
                .await,
            );
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_type_a_parameter_compared_with_an_array_column_or_a_subquery() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TYPE mood AS ENUM ('sad', 'glad')")
            .await;
        session
            .rows(
                "CREATE TABLE t (id INT PRIMARY KEY, tags TEXT[], seen TIMESTAMPTZ[], \
                 nets CIDR[], v VARCHAR(5), net CIDR, at TIMESTAMPTZ)",
            )
            .await;
        session
            .rows(
                "INSERT INTO t VALUES \
                 (1, '{a}', '{\"2024-01-01 00:00:00+00\"}', '{10.0.0.0/24}', 'a', \
                  '10.0.0.0/24', '2024-01-01 00:00:00+00'), \
                 (2, '{b}', '{\"2024-02-01 00:00:00+00\"}', '{10.0.1.0/24}', 'b', \
                  '10.0.1.0/24', '2024-02-01 00:00:00+00')",
            )
            .await;
        let late = "2024-02-01 00:00:00+00";
        let cases: [Predicate<'_>; 12] = [
            ("$1 = ANY (tags)", &["b"], &[25], "2"),
            ("$1 <> ALL (tags)", &["a"], &[25], "2"),
            ("$1 = ANY (seen)", &[late], &[1184], "2"),
            ("$1 = ANY (nets)", &["10.0.1.0/24"], &[869], "2"),
            ("tags = $1", &["{b}"], &[1009], "2"),
            (
                "$1 IN (SELECT v FROM t u WHERE u.id = t.id)",
                &["b"],
                &[25],
                "2",
            ),
            (
                "$1 = ANY (SELECT net FROM t u WHERE u.id = t.id)",
                &["10.0.1.0/24"],
                &[869],
                "2",
            ),
            ("$1 IN (v)", &["b"], &[25], "2"),
            ("$1 = at", &[late], &[1184], "2"),
            (
                "$1 BETWEEN at AND $2",
                &["2024-01-15 00:00:00+00", late],
                &[1184, 1184],
                "1",
            ),
            (
                "CASE v WHEN $1 THEN true ELSE false END",
                &["b"],
                &[25],
                "2",
            ),
            (
                "CASE net WHEN $1 THEN true ELSE false END",
                &["10.0.1.0/24"],
                &[869],
                "2",
            ),
        ];

        // Act
        let mut outcomes = Vec::new();
        for (predicate, parameters, types, id) in cases {
            let parameters = parameters
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>();
            let statements = [
                format!("SELECT id FROM t WHERE {predicate}"),
                format!("UPDATE t SET id = id WHERE {predicate} RETURNING id"),
            ];

            for sql in statements {
                outcomes.push(outcome(&mut session, &sql, &parameters, types, &[id]).await);
            }
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_type_a_parameter_compared_with_a_vector_column() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("CREATE EXTENSION vector").await;
        session
            .rows("CREATE TABLE t (id INT PRIMARY KEY, v VECTOR(3))")
            .await;
        session
            .rows("INSERT INTO t VALUES (1, '[1,2,3]'), (2, '[4,5,6]')")
            .await;
        let (vector, _) = session
            .described_rows("SELECT $1::vector", &[], &["[4,5,6]"])
            .await;
        let high = ["[4,5,6]".to_owned()];

        // Act
        let mut outcomes = Vec::new();
        for (predicate, id) in [("v = $1", "2"), ("v <> $1", "1"), ("v < $1", "1")] {
            let sql = format!("SELECT id FROM t WHERE {predicate}");
            outcomes.push(outcome(&mut session, &sql, &high, &vector, &[id]).await);
        }

        // Assert
        assert_outcomes(outcomes);
    });
}

#[test]
fn should_match_rows_by_an_object_identifier_parameter() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let sql = "SELECT typname FROM pg_type WHERE oid = $1";

        // Act
        let (described, rows) = session.described_rows(sql, &[], &["23"]).await;

        // Assert
        assert_eq!(
            (described, rows),
            (vec![26], vec![vec![Some("int4".to_owned())]])
        );
    });
}
