use std::cmp::Ordering;

use cassie_core::{
    catalog::{
        controlled_name::name_matches_controlled, object_identity, scope,
        storage_metadata::compare_histogram_endpoints, SequenceCursor, SequenceMeta,
    },
    request::{text::TextRequest, Interruption, RequestCancellation, RequestMemory},
    types::{
        extended::numeric::NumericTypmod, object_id, DataType, EnumMember, EnumRef, EnumType,
        EnumValue, ExtendedType,
    },
};

use super::{kernel, text, CassieStressRunner, HEAVY, SHORT, TYPICAL};

pub(super) fn run(runner: &mut CassieStressRunner) {
    names(runner);
    types(runner);
    sequence(runner);
}

fn names(runner: &mut CassieStressRunner) {
    for (name, stored, requested, matches) in [
        (
            "core_scope_plain",
            "db.public.orders",
            "PUBLIC.Orders",
            true,
        ),
        (
            "core_scope_quoted",
            r#"db.public."Order.Items""Live""#,
            r#""Order.Items""Live""#,
            true,
        ),
        (
            "core_scope_miss",
            "db.public.orders",
            "archive.orders",
            false,
        ),
    ] {
        kernel(
            runner,
            name,
            TYPICAL,
            || (stored, requested),
            |&(a, b)| scope::name_matches(a, b),
            |result| assert_eq!(result, matches),
        );
    }
    kernel(
        runner,
        "core_scope_controlled",
        HEAVY,
        || {
            (
                RequestCancellation::new(),
                RequestMemory::new(2_048),
                r#"db.public."Order.Items""#,
                r#"PUBLIC."Order.Items""#,
            )
        },
        |(cancel, memory, stored, request)| {
            let controls = TextRequest::new(Interruption::new(None, cancel), memory);
            name_matches_controlled(stored, request, &controls)
        },
        |result| assert!(result.expect("admitted suffix match")),
    );
    text(
        runner,
        "core_path_escape",
        TYPICAL,
        r#"DB."a.b"."c""d""#,
        scope::split_identifier_path,
        |result| assert_eq!(result.expect("path"), ["db", "a.b", "c\"d"]),
    );
    text(
        runner,
        "core_path_invalid",
        TYPICAL,
        r#"db.public."open"#,
        scope::split_identifier_path,
        |result| assert!(result.is_err()),
    );
    kernel(
        runner,
        "core_scope_canonical",
        TYPICAL,
        || ("db", "public", "A.B"),
        |&(db, schema, name)| scope::canonical_relation_name(db, schema, name),
        |result| assert_eq!(result, r#"db.public."A.B""#),
    );
    text(
        runner,
        "core_oid_text",
        SHORT,
        "-1",
        object_id::parse_oid_text,
        |result| assert_eq!(result, Ok(u32::MAX)),
    );
    text(
        runner,
        "core_oid_index",
        SHORT,
        "db.public.Orders_idx",
        object_identity::stable_index_oid,
        |oid| assert_eq!(oid, 0x94e2_8f06),
    );
}

fn status_type() -> EnumRef {
    EnumRef::new(EnumType {
        oid: 20_000,
        array_oid: 20_001,
        qualified_name: "db.public.status".into(),
        name: "status".into(),
        revision: 1,
        members: (1..=64_u16)
            .map(|n| EnumMember {
                member_id: 21_000 + u64::from(n),
                label: format!("stage_{n}"),
                sort_order: f32::from(n),
                uncommitted: false,
            })
            .collect(),
    })
}

fn types(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_type_parse",
        TYPICAL,
        "NUMERIC(20, 4)[]",
        DataType::parse_sql,
        |result| {
            assert_eq!(
                result.expect("array"),
                DataType::Array(Box::new(DataType::Extended(ExtendedType::Numeric(Some(
                    NumericTypmod {
                        precision: 20,
                        scale: 4
                    }
                )))))
            );
        },
    );
    kernel(
        runner,
        "core_type_oid",
        SHORT,
        || DataType::Array(Box::new(DataType::BigInt)),
        DataType::type_oid,
        |oid| assert_eq!(oid, 1016),
    );
    kernel(
        runner,
        "core_enum_label",
        TYPICAL,
        status_type,
        |descriptor| EnumValue::parse_label(descriptor, "stage_64"),
        |result| assert_eq!(result.expect("known label").member_id(), 21_064),
    );
    kernel(
        runner,
        "core_histogram_numeric",
        TYPICAL,
        || ("9.75", "10"),
        |&(left, right)| compare_histogram_endpoints(left, right),
        |order| assert_eq!(order, Ordering::Less),
    );
}

fn sequence(runner: &mut CassieStressRunner) {
    for (name, last, expected) in [
        ("core_sequence_next", 41, Ok(42)),
        ("core_sequence_exhausted", i64::MAX, Err("2200H")),
    ] {
        kernel(
            runner,
            name,
            SHORT,
            || {
                (
                    SequenceCursor {
                        last_value: last,
                        is_called: true,
                    },
                    SequenceMeta::new("s", DataType::BigInt).parameters(),
                )
            },
            |(cursor, params)| {
                let mut next = *cursor;
                next.next("s", params)
            },
            |result| assert_eq!(result.map_err(|e| e.sqlstate), expected),
        );
    }
}
