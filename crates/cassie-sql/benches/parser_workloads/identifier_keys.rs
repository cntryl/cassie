use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_sql::column_identifier::ColumnIdentifierPath;

use super::{case, with_setup_time, SCALES};

const KEYS_PER_IDENTIFIER: u64 = 3;

#[derive(Debug, PartialEq, Eq)]
struct Keys {
    lookup: String,
    namespace: String,
    stored: String,
}

struct Identifier {
    reference: String,
    stored_name: String,
    expected: Keys,
}

fn should_generate_lookup_and_declared_keys_for_each_spelling(
    fixture: &Identifier,
    path: &ColumnIdentifierPath,
) {
    // Arrange
    let name = &fixture.stored_name;

    // Act
    let keys = generate_keys(path, name);

    // Assert
    assert_eq!(keys, fixture.expected, "{}", fixture.reference);
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for size in SCALES {
        let case = case(
            "identifier_keys",
            &format!("{size}-identifiers"),
            size,
            OperationUnit::Key,
        )
        .parameter("keys_per_identifier", KEYS_PER_IDENTIFIER.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }

        let setup_started = Instant::now();
        let fixtures = (0..size).map(identifier).collect::<Vec<_>>();
        let paths = fixtures
            .iter()
            .map(|fixture| {
                ColumnIdentifierPath::parse(&fixture.reference).expect("valid column reference")
            })
            .collect::<Vec<_>>();
        for (fixture, path) in fixtures.iter().zip(&paths) {
            should_generate_lookup_and_declared_keys_for_each_spelling(fixture, path);
        }
        let units = u64::try_from(paths.len()).expect("fixture count fits u64");
        let case = with_setup_time(case, setup_started.elapsed());
        runner.measure_counted_batch(case, 64, || {
            let keys = paths
                .iter()
                .zip(&fixtures)
                .map(|(path, fixture)| {
                    generate_keys(black_box(path), black_box(&fixture.stored_name))
                })
                .collect::<Vec<_>>();
            black_box(keys);
            KEYS_PER_IDENTIFIER * units
        });
    }
}

fn generate_keys(path: &ColumnIdentifierPath, stored_name: &str) -> Keys {
    Keys {
        lookup: path.lookup_key(),
        namespace: path.namespace_key(),
        stored: ColumnIdentifierPath::stored_field_key(stored_name),
    }
}

fn identifier(index: usize) -> Identifier {
    let (reference, stored_name, stored, lookup_prefix, namespace_prefix) = match index % 6 {
        0 => (
            format!("Field{index}"),
            format!("field{index}"),
            format!("field{index}"),
            "",
            "",
        ),
        1 => (
            format!("APP.Catalog.View.Field{index}"),
            format!("field{index}"),
            format!("field{index}"),
            "app.catalog.view.",
            "app.catalog.view.",
        ),
        2 => (
            format!(r#""MixedAlias"."MixedField{index}""#),
            format!("MixedField{index}"),
            format!(r#""MixedField{index}""#),
            "mixedalias.",
            "\"MixedAlias\".",
        ),
        3 => (
            format!(r#"app."with.dot {index}""#),
            format!("with.dot {index}"),
            format!(r#""with.dot {index}""#),
            "app.",
            "app.",
        ),
        4 => (
            format!(r#"app."double""quote_{index}""#),
            format!("double\"quote_{index}"),
            format!(r#""double""quote_{index}""#),
            "app.",
            "app.",
        ),
        _ => (
            format!(r#"app."Ärg_lower_case_non_ascii_long_identifier_{index}""#),
            format!("Ärg_lower_case_non_ascii_long_identifier_{index}"),
            format!("Ärg_lower_case_non_ascii_long_identifier_{index}"),
            "app.",
            "app.",
        ),
    };
    Identifier {
        reference,
        stored_name,
        expected: Keys {
            lookup: format!("{lookup_prefix}{stored}"),
            namespace: format!("{namespace_prefix}{stored}"),
            stored,
        },
    }
}
