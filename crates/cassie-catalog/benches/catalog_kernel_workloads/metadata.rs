use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_catalog::builtin_identity::builtin_identities;
use cassie_catalog::object_identity::{quote_identifier, signature};
use cassie_catalog::state::stored_name;
use cassie_catalog::CatalogRevisions;

use super::{lookup, measure, operation, text_evidence, VARIANTS};

mod fields;

pub(super) fn run(runner: &mut CassieStressRunner) {
    fields::run(runner);
    stored_names(runner);
    revisions(runner);
    identifier_quoting(runner);
    signature_parsing(runner);
}

fn stored_names(runner: &mut CassieStressRunner) {
    for workload in [
        "catalog_stored_name_exact",
        "catalog_stored_name_fallback",
        "catalog_stored_name_ambiguous",
    ] {
        measure(
            runner,
            lookup(workload).parameter("map_entries", "48"),
            64,
            || {
                let mut entries = HashMap::new();
                for i in 0..VARIANTS {
                    entries.insert(format!("app.item_{i}"), true);
                    entries.insert(format!("other.app.item_{i}"), true);
                    entries.insert(format!("bench.app.report_{i}"), true);
                    entries.insert(format!("other.app.report_{i}"), false);
                    entries.insert(format!("bench.app.common_{i}"), true);
                    entries.insert(format!("other.app.common_{i}"), true);
                }
                let inputs = std::array::from_fn(|i| match workload {
                    "catalog_stored_name_exact" => {
                        let name = format!("app.item_{i}");
                        (name.clone(), Some(name))
                    }
                    "catalog_stored_name_fallback" => (
                        format!("APP.REPORT_{i}"),
                        Some(format!("bench.app.report_{i}")),
                    ),
                    _ => (format!("APP.COMMON_{i}"), None),
                });
                (entries, inputs)
            },
            |entries, (request, _)| stored_name(entries, request, |eligible| *eligible),
            |_, (_, expected), actual| assert_eq!(&actual, expected),
            |actual| actual.as_deref().map_or(1, text_evidence),
        );
    }
}

struct Revision {
    catalog: CatalogRevisions,
    binding: u64,
    publication: u64,
}

fn revision_inputs() -> ((), [Revision; VARIANTS]) {
    (
        (),
        std::array::from_fn(|i| {
            let catalog = CatalogRevisions::default();
            let binding = u64::try_from(i).expect("variant index fits u64") + 1;
            for _ in 0..binding {
                catalog.bump_catalog_revision();
            }
            for _ in 0..2 {
                catalog.bump_maintenance_revision();
            }
            Revision {
                catalog,
                binding,
                publication: binding + 2,
            }
        }),
    )
}

fn revisions(runner: &mut CassieStressRunner) {
    measure(
        runner,
        lookup("catalog_revision_publication"),
        128,
        revision_inputs,
        |(), variant| variant.catalog.version(),
        |(), variant, actual| assert_eq!(actual, variant.publication),
        |actual| actual,
    );
    measure(
        runner,
        lookup("catalog_revision_binding"),
        128,
        revision_inputs,
        |(), variant| variant.catalog.binding_revision(),
        |(), variant, actual| assert_eq!(actual, variant.binding),
        |actual| actual,
    );
    measure(
        runner,
        lookup("catalog_not_null_memo_hit"),
        64,
        || {
            let revisions = CatalogRevisions::default();
            let entries = std::array::from_fn(|i| {
                let name = format!("bench.app.required_{i}");
                let fields = (0..=i)
                    .map(|field| format!("required_{field}"))
                    .collect::<BTreeSet<_>>();
                let cached = revisions.not_null_fields(&name, || fields.clone());
                (name, fields, cached)
            });
            (revisions, entries)
        },
        |revisions, (name, _, _)| {
            revisions.not_null_fields(name, || panic!("primed memo must not derive"))
        },
        |_, (_, expected, prime), actual| {
            assert_eq!(actual.as_ref(), expected);
            assert!(Arc::ptr_eq(&actual, prime));
        },
        |actual| u64::try_from(actual.len()).expect("field count fits u64"),
    );
}

fn identifier_quoting(runner: &mut CassieStressRunner) {
    for (workload, spellings) in [
        (
            "catalog_quote_identifier_plain",
            [
                ("item_0", "item_0"),
                ("_item_1", "_item_1"),
                ("item_2", "item_2"),
                ("item_03", "item_03"),
                ("item_4_field", "item_4_field"),
                ("item_5", "item_5"),
                ("_item_6", "_item_6"),
                ("item_7_table", "item_7_table"),
            ],
        ),
        (
            "catalog_quote_identifier_escaped",
            [
                ("Item_0", r#""Item_0""#),
                ("select", r#""select""#),
                ("item 2", r#""item 2""#),
                ("3item", r#""3item""#),
                (r#"i"tem4"#, r#""i""tem4""#),
                ("café", r#""café""#),
                ("item.6", r#""item.6""#),
                ("item-7", r#""item-7""#),
            ],
        ),
    ] {
        measure(
            runner,
            operation(workload),
            96,
            || (builtin_identities(), spellings),
            |_, (name, _)| quote_identifier(name),
            |_, (_, expected), actual| assert_eq!(actual, *expected),
            |actual| text_evidence(&actual),
        );
    }
}

fn signature_parsing(runner: &mut CassieStressRunner) {
    measure(
        runner,
        operation("catalog_signature_parse_nested"),
        48,
        || {
            (
                (),
                [
                    (
                        r#"app."run(0)"(numeric(8, 2), "a,b", integer[])"#,
                        r#"app."run(0)""#,
                        ["numeric(8, 2)", r#""a,b""#, "integer[]"],
                    ),
                    (
                        r#"app."run(1)"(numeric(9, 3), "x,y", text[][])"#,
                        r#"app."run(1)""#,
                        ["numeric(9, 3)", r#""x,y""#, "text[][]"],
                    ),
                    (
                        r#"app."run(2)"(numeric(12, 3), "c,d", name[])"#,
                        r#"app."run(2)""#,
                        ["numeric(12, 3)", r#""c,d""#, "name[]"],
                    ),
                    (
                        r#"app."run(3)"(numeric(8, 5), "e,f", bigint[])"#,
                        r#"app."run(3)""#,
                        ["numeric(8, 5)", r#""e,f""#, "bigint[]"],
                    ),
                    (
                        r#"app."run(4)"(numeric(18, 6), "g,h", boolean[])"#,
                        r#"app."run(4)""#,
                        ["numeric(18, 6)", r#""g,h""#, "boolean[]"],
                    ),
                    (
                        r#"app."run(5)"(numeric(8, 1), "i,j", smallint[])"#,
                        r#"app."run(5)""#,
                        ["numeric(8, 1)", r#""i,j""#, "smallint[]"],
                    ),
                    (
                        r#"app."run(6)"(numeric(7, 2), "k,l", real[])"#,
                        r#"app."run(6)""#,
                        ["numeric(7, 2)", r#""k,l""#, "real[]"],
                    ),
                    (
                        r#"app."run(7)"(numeric(5, 4), "m,n", double precision[])"#,
                        r#"app."run(7)""#,
                        ["numeric(5, 4)", r#""m,n""#, "double precision[]"],
                    ),
                ],
            )
        },
        |(), (text, _, _)| signature(text).expect("valid fixture signature"),
        |(), (_, name, arguments), actual| {
            assert_eq!(actual.0, *name);
            assert_eq!(actual.1, *arguments);
        },
        |(name, arguments)| {
            text_evidence(&name)
                + arguments
                    .iter()
                    .map(|argument| text_evidence(argument))
                    .sum::<u64>()
        },
    );
}
