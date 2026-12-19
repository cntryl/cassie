use cassie_bench_support::stress::CassieStressRunner;
use cassie_catalog::builtin_identity::{
    builtin_array_element_oid, builtin_array_oid, builtin_identities,
};
use cassie_catalog::object_identity::{builtin_type_oid, resolve_operator_signature};

use super::{lookup, measure, measure_checked, optional_oid, text_evidence, VARIANTS};

// Exact built-in identities from the checked-in catalog rows.
const TYPES: [(&str, u32, u32); VARIANTS] = [
    ("bool", 16, 1000),
    ("text", 25, 1009),
    ("int2", 21, 1005),
    ("int4", 23, 1007),
    ("int8", 20, 1016),
    ("float4", 700, 1021),
    ("float8", 701, 1022),
    ("numeric", 1700, 1231),
];

pub(super) fn run(runner: &mut CassieStressRunner) {
    type_rows(runner);
    array_rows(runner);
    routine_rows(runner);
    parsed_identities(runner);
}

fn type_rows(runner: &mut CassieStressRunner) {
    measure_checked(
        runner,
        lookup("catalog_builtin_oid_hit"),
        96,
        || (builtin_identities(), TYPES),
        |identities, (name, oid, array)| {
            let row = identities.type_by_oid(*oid).expect("known type OID");
            assert_eq!(row.name, *name);
            assert_eq!(row.oid, *oid);
            assert_eq!(row.array, *array);
        },
        |identities, (_, oid, _)| {
            identities
                .type_by_oid(*oid)
                .map_or(1, |row| text_evidence(&row.name))
        },
    );
    measure(
        runner,
        lookup("catalog_builtin_name_hit"),
        96,
        || (builtin_identities(), TYPES),
        |identities, (name, _, _)| {
            identities
                .type_by_name(name)
                .map(|row| (row.oid, row.array))
        },
        |_, (_, oid, array), actual| assert_eq!(actual, Some((*oid, *array))),
        |result| result.map_or(1, |(oid, array)| u64::from(oid) + u64::from(array)),
    );
    measure(
        runner,
        lookup("catalog_builtin_name_miss"),
        96,
        || {
            (
                builtin_identities(),
                [
                    "missing_bool",
                    "missing_text",
                    "missing_int2",
                    "missing_int4",
                    "missing_int8",
                    "missing_float4",
                    "missing_float8",
                    "missing_numeric",
                ],
            )
        },
        |identities, name| identities.type_by_name(name).map(|row| row.oid),
        |_, _, actual| assert_eq!(actual, None),
        optional_oid,
    );
}

fn array_rows(runner: &mut CassieStressRunner) {
    measure(
        runner,
        lookup("catalog_builtin_array_oid"),
        96,
        || (builtin_identities(), TYPES),
        |_, (_, oid, _)| builtin_array_oid(*oid),
        |_, (_, _, array), actual| assert_eq!(actual, Some(*array)),
        optional_oid,
    );
    measure(
        runner,
        lookup("catalog_builtin_array_element"),
        96,
        || (builtin_identities(), TYPES),
        |_, (_, _, array)| builtin_array_element_oid(*array),
        |_, (_, oid, _), actual| assert_eq!(actual, Some(*oid)),
        optional_oid,
    );
}

fn routine_rows(runner: &mut CassieStressRunner) {
    let rows: [(&str, &[u32]); VARIANTS] = [
        ("abs", &[1394, 1395, 1396, 1397, 1398, 1705]),
        ("sqrt", &[1344, 1730]),
        ("upper", &[871, 3849, 4236]),
        ("lower", &[870, 3848, 4235]),
        ("round", &[1342, 1707, 1708]),
        ("trunc", &[753, 1343, 1709, 1710, 4112]),
        ("length", &[1317, 1318, 1530, 1531, 1681, 1713, 2010, 3711]),
        ("mod", &[940, 941, 947, 1728]),
    ];
    measure_checked(
        runner,
        lookup("catalog_builtin_routine_overloads"),
        64,
        || (builtin_identities(), rows),
        |identities, (name, expected)| {
            let actual = identities
                .procs_named(name)
                .map(|row| row.oid)
                .collect::<Vec<_>>();
            assert_eq!(actual, *expected);
        },
        |identities, (name, _)| {
            identities
                .procs_named(name)
                .map(|row| u64::from(row.oid))
                .sum()
        },
    );
}

fn parsed_identities(runner: &mut CassieStressRunner) {
    measure(
        runner,
        lookup("catalog_builtin_type_parse"),
        32,
        || {
            (
                builtin_identities(),
                [
                    ("boolean", 16),
                    ("pg_catalog.text[][]", 1009),
                    (" SMALLINT ", 21),
                    ("integer[7]", 1007),
                    ("bigint", 20),
                    ("real[]", 1021),
                    ("double /* precision spacing */ precision", 701),
                    ("numeric(12, 2)[]", 1231),
                ],
            )
        },
        |_, (text, _)| builtin_type_oid(text),
        |_, (_, oid), actual| assert_eq!(actual, Ok(Some(*oid))),
        |result| optional_oid(result.expect("valid built-in type spelling")),
    );
    measure(
        runner,
        lookup("catalog_operator_signature"),
        32,
        || {
            (
                builtin_identities(),
                [
                    ("=(boolean,boolean)", 91),
                    ("=(text,text)", 98),
                    ("=(smallint,smallint)", 94),
                    ("=(integer,integer)", 96),
                    ("=(bigint,bigint)", 410),
                    ("=(real,real)", 620),
                    ("=(double precision,double precision)", 670),
                    ("=(numeric(8,3),numeric(12,4))", 1752),
                ],
            )
        },
        |_, (text, _)| resolve_operator_signature(text),
        |_, (_, oid), actual| assert_eq!(actual, Ok(Some(*oid))),
        |result| optional_oid(result.expect("valid operator signature")),
    );
}
