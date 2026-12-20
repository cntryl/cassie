use std::collections::BTreeSet;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_ddl::domain_view_text::rewrite_cast_targets;
use cassie_ddl::enum_view_text::{followed_by_cast_to, quote_identifier, tokens, Token, TokenKind};
use cassie_ddl::lifecycle::composite_field_rename::{rename_field_selections, FieldRename};
use cassie_ddl::lifecycle::relation_reference_text::{
    apply_relation_replacements, possible_table_reference,
};
use cassie_ddl::lifecycle::schema_qualifier_rewrite::rewrite_schema_qualifiers;

use super::{kernel, measure, optional_text_evidence, text_evidence};

pub(super) fn run(runner: &mut CassieStressRunner) {
    casts(runner);
    schema_qualifiers(runner);
    relation_references(runner);
    field_selections(runner);
    enum_literal(runner);
}

struct CastFixture {
    sql: String,
    from: String,
    to: String,
    expected: Option<String>,
}

impl CastFixture {
    fn new(i: usize, workload: &str) -> Self {
        let from = format!("app.mood_{i}");
        let to = format!("archive.next_mood_{i}");
        let (sql, expected) = match workload {
            "ddl_cast_targets_operator" => (
                format!("SELECT v::{from}, 'v::{from}', w::int FROM records"),
                Some(format!("SELECT v::{to}, 'v::{from}', w::int FROM records")),
            ),
            "ddl_cast_targets_function" => (
                format!("SELECT CAST((v + {i}) AS {from}) AS value, '{from}' FROM records"),
                Some(format!("SELECT CAST((v + {i}) AS {to}) AS value, '{from}' FROM records")),
            ),
            _ => (
                format!("SELECT $$z::{from}$$, E'z::{from}', 'z::{from}', x::int /* outer /* y::{from} */ done */"),
                None,
            ),
        };
        Self {
            sql,
            from,
            to,
            expected,
        }
    }
}

fn casts(runner: &mut CassieStressRunner) {
    for workload in [
        "ddl_cast_targets_operator",
        "ddl_cast_targets_function",
        "ddl_cast_targets_protected_miss",
    ] {
        measure(
            runner,
            kernel(workload),
            48,
            || std::array::from_fn(|i| CastFixture::new(i, workload)),
            |input| {
                rewrite_cast_targets(&input.sql, &|name| {
                    (name == input.from).then(|| input.to.clone())
                })
            },
            |input, actual| assert_eq!(actual, input.expected),
            |actual| optional_text_evidence(actual.as_deref()),
        );
    }
}

struct QualifierFixture {
    sql: String,
    schema: String,
    next: String,
    relations: Option<BTreeSet<Vec<String>>>,
    expected: String,
}

impl QualifierFixture {
    fn new(i: usize, workload: &str) -> Self {
        let schema = format!("app_{i}");
        let next = format!("Archive_{i}");
        let (sql, relations, expected) = match workload {
            "ddl_schema_qualifier_fallback" => (
                format!("SELECT {schema}.func(x), 'db.{schema}.source' FROM db.{schema}.source"),
                None,
                format!(r#"SELECT "{next}".func(x), 'db.{schema}.source' FROM db."{next}".source"#),
            ),
            "ddl_schema_qualifier_parsed" => (
                format!("SELECT {schema}.col, {schema}.func(x), x::{schema}.typ FROM {schema}.source AS {schema}"),
                Some(BTreeSet::from([vec![schema.clone(), "source".to_owned()]])),
                format!(r#"SELECT {schema}.col, "{next}".func(x), x::"{next}".typ FROM "{next}".source AS {schema}"#),
            ),
            _ => {
                let text = format!(r#"SELECT "{schema}.x", '${schema}.x', $tag${schema}.x$tag$ /* {schema}.ignored */ FROM source"#);
                (text.clone(), None, text)
            }
        };
        Self {
            sql,
            schema,
            next,
            relations,
            expected,
        }
    }
}

fn schema_qualifiers(runner: &mut CassieStressRunner) {
    for workload in [
        "ddl_schema_qualifier_fallback",
        "ddl_schema_qualifier_parsed",
        "ddl_schema_qualifier_protected_miss",
    ] {
        measure(
            runner,
            kernel(workload),
            32,
            || std::array::from_fn(|i| QualifierFixture::new(i, workload)),
            |input| {
                rewrite_schema_qualifiers(
                    &input.sql,
                    &input.schema,
                    &input.next,
                    input.relations.as_ref(),
                    &quote_identifier,
                )
            },
            |input, actual| assert_eq!(actual, input.expected),
            |actual| text_evidence(&actual),
        );
    }
}

fn relation_references(runner: &mut CassieStressRunner) {
    for (workload, hit) in [
        ("ddl_table_reference_hit", true),
        ("ddl_table_reference_protected_miss", false),
    ] {
        measure(
            runner,
            kernel(workload),
            48,
            || {
                std::array::from_fn(|i| {
                    let table = format!("items_{i}");
                    let sql = if hit {
                        format!("SELECT '{table}' FROM staging JOIN app.{table} ON true")
                    } else {
                        format!(
                            r#"SELECT '{table}', "{table}.x", $$JOIN {table}$$ /* FROM {table} */ FROM staging"#
                        )
                    };
                    (sql, table)
                })
            },
            |(sql, table)| possible_table_reference(sql, table),
            |_, actual| assert_eq!(actual, hit),
            u64::from,
        );
    }
    measure(
        runner,
        kernel("ddl_apply_relation_replacements").parameter("input_ownership", "cloned"),
        64,
        || {
            std::array::from_fn(|i| {
                let old = format!("app.records_{i}");
                let new = format!("archive.logs_{i}");
                let sql = format!("SELECT '{old}' FROM {old} a JOIN {old} b ON true");
                let expected = format!("SELECT '{old}' FROM {new} a JOIN {new} b ON true");
                let offsets = sql
                    .match_indices(&old)
                    .skip(1)
                    .map(|(start, name)| (start, start + name.len(), new.clone()))
                    .collect::<Vec<_>>();
                (sql, offsets, expected)
            })
        },
        |(sql, replacements, _)| apply_relation_replacements(sql, replacements.clone()),
        |(_, _, expected), actual| assert_eq!(actual.as_deref(), Some(expected.as_str())),
        |actual| optional_text_evidence(actual.as_deref()),
    );
}

struct Selection {
    sql: String,
    from: String,
    to: String,
    aliases: BTreeSet<String>,
    expected: FieldRename,
}

impl Selection {
    fn new(i: usize, ambiguous: bool) -> Self {
        let from = format!("score_{i}");
        let to = format!("Renamed_{i}");
        let aliases = BTreeSet::from(["base".to_owned()]);
        let (sql, query) = if ambiguous {
            (
                format!("SELECT alias.{from}, '(v).{from}' FROM (SELECT (v).* FROM base) alias"),
                None,
            )
        } else {
            (
                format!("SELECT base.{from}, (v).{from} FROM base WHERE (v).{from} > {i}"),
                Some(format!(
                    r#"SELECT base.{from}, (v)."{to}" AS {from} FROM base WHERE (v)."{to}" > {i}"#
                )),
            )
        };
        let expected = FieldRename { query, ambiguous };
        Self {
            sql,
            from,
            to,
            aliases,
            expected,
        }
    }
}

fn field_selections(runner: &mut CassieStressRunner) {
    for (workload, ambiguous) in [
        ("ddl_composite_field_rename", false),
        ("ddl_composite_field_ambiguous", true),
    ] {
        measure(
            runner,
            kernel(workload),
            40,
            || std::array::from_fn(|i| Selection::new(i, ambiguous)),
            |input| {
                rename_field_selections(
                    &input.sql,
                    &input.from,
                    &input.to,
                    &input.aliases,
                    &quote_identifier,
                )
            },
            |input, actual| assert_eq!(actual, input.expected),
            |actual| optional_text_evidence(actual.query.as_deref()) + u64::from(actual.ambiguous),
        );
    }
}

struct LiteralCast {
    sql: String,
    tokens: Vec<Token>,
    literal_index: usize,
    wanted: String,
    expected: bool,
}

impl LiteralCast {
    fn new(i: usize) -> Self {
        let cast = format!("mood_{i}");
        let expected = i < 6;
        let (sql, literal_index, wanted) = if i.is_multiple_of(2) {
            let wanted = if expected {
                cast.clone()
            } else {
                format!("other_{i}")
            };
            (format!("SELECT 'value_{i}'::app.{cast}"), 1, wanted)
        } else if expected {
            (format!("SELECT CAST('value_{i}' AS app.{cast})"), 2, cast)
        } else {
            (format!("SELECT 'value_{i}' AS {cast}"), 1, cast)
        };
        let tokens = tokens(&sql);
        Self {
            sql,
            tokens,
            literal_index,
            wanted,
            expected,
        }
    }
}

fn enum_literal(runner: &mut CassieStressRunner) {
    measure(
        runner,
        kernel("ddl_enum_literal_cast"),
        96,
        || std::array::from_fn(LiteralCast::new),
        |input| {
            followed_by_cast_to(
                &input.sql,
                &input.tokens,
                input.literal_index,
                &input.wanted,
            )
        },
        |input, actual| {
            assert_eq!(input.tokens[input.literal_index].kind, TokenKind::Literal);
            assert_eq!(actual, input.expected);
        },
        u64::from,
    );
}
