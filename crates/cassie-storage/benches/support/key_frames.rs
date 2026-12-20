use cassie_bench_support::{performance_benchmarks::FixtureClass, stress};
use cassie_storage::key_codec::{encode_key, encode_prefix, encode_u64_component};
use cntryl_lexkey::Encoder;
use std::{hint::black_box, time::Instant};

const BATCH: u64 = 64;
const ROW_FAMILY: &[u8] = b"\x10";

#[derive(Clone, Copy)]
enum Shape {
    EmptyPrefix,
    RowKey,
    BinaryKey,
    WidePrefix,
}

fn should_preserve_frame_bytes(shape: Shape, parts: &[Vec<&[u8]>]) {
    // Arrange
    let family = shape.family();
    if matches!(shape, Shape::EmptyPrefix) {
        assert_eq!(encode_prefix(family, &[]), b"cassie\0\x01\0enum-type\0");
    }
    let mut previous = None;
    for components in parts {
        let mut flat = vec![b"cassie".as_slice(), b"\x01", family];
        flat.extend(components);
        let mut expected = Encoder::with_capacity(0);
        expected.encode_composite_into_buf(&flat);
        if shape.is_prefix() {
            expected.push_separator();
        }

        // Act
        let actual = shape.encode(components);

        // Assert
        assert_eq!(actual, expected.as_slice());
        if matches!(shape, Shape::RowKey) {
            assert!(actual.starts_with(&encode_prefix(family, &components[..1])));
            assert!(previous.as_ref().is_none_or(|key| key < &actual));
            previous = Some(actual);
        }
    }
}

impl Shape {
    fn scale(self) -> &'static str {
        match self {
            Self::EmptyPrefix => "empty-prefix",
            Self::RowKey => "row-key",
            Self::BinaryKey => "binary-key",
            Self::WidePrefix => "wide-prefix",
        }
    }

    fn family(self) -> &'static [u8] {
        match self {
            Self::EmptyPrefix => b"enum-type",
            Self::RowKey => ROW_FAMILY,
            Self::BinaryKey => b"benchmark-binary",
            Self::WidePrefix => b"benchmark-compound",
        }
    }

    fn is_prefix(self) -> bool {
        matches!(self, Self::EmptyPrefix | Self::WidePrefix)
    }

    fn encode(self, parts: &[&[u8]]) -> Vec<u8> {
        if self.is_prefix() {
            encode_prefix(self.family(), parts)
        } else {
            encode_key(self.family(), parts)
        }
    }

    fn components(self, ordinal: u64) -> Vec<Vec<u8>> {
        match self {
            Self::EmptyPrefix => Vec::new(),
            Self::RowKey => vec![
                encode_u64_component(7),
                format!("row-{ordinal:02}").into_bytes(),
            ],
            Self::BinaryKey => vec![
                vec![],
                b"left\0right".to_vec(),
                vec![0xff, u8::try_from(ordinal).expect("fixture byte fits")],
                vec![],
            ],
            Self::WidePrefix => vec![
                b"tenant-07".to_vec(),
                encode_u64_component(7),
                b"orders_by_date".to_vec(),
                b"2026-07-01".to_vec(),
                b"north-america".to_vec(),
                b"recorded".to_vec(),
                encode_u64_component(ordinal),
                format!("row-{ordinal:02}").into_bytes(),
            ],
        }
    }
}

pub fn measure(runner: &mut stress::CassieStressRunner) {
    for shape in [
        Shape::EmptyPrefix,
        Shape::RowKey,
        Shape::BinaryKey,
        Shape::WidePrefix,
    ] {
        let case = stress::StressCase::new("storage_key_frame", shape.scale()).runtime_contract(
            stress::FixtureDeclaration::new(
                FixtureClass::Kernel,
                0,
                "tier1_hotpath_keys/storage_key_frame",
            ),
            stress::OperationUnit::Key,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let owned = (0..BATCH)
            .map(|index| shape.components(index))
            .collect::<Vec<_>>();
        let parts = owned
            .iter()
            .map(|items| items.iter().map(Vec::as_slice).collect())
            .collect::<Vec<Vec<&[u8]>>>();
        should_preserve_frame_bytes(shape, &parts);
        runner.measure_micro_batch(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            ),
            BATCH,
            || {
                for components in &parts {
                    black_box(shape.encode(black_box(components)));
                }
                BATCH
            },
        );
    }
}
