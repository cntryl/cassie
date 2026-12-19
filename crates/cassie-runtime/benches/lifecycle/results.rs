//! Build, render, retain and expose results through production controls.
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::{
    request::RequestMemory,
    types::{
        extended::{numeric, temporal::TemporalSession},
        DataType, ExtendedType, SqlArray, TypedValue, Value,
    },
};
use cassie_runtime::{
    controls::{ExecutionSettings, QueryCancellationHandle, QueryExecutionControls},
    CassieError, ColumnMeta, QueryResult,
};

use super::{controls, Sample, BUDGET};

fn should_publish_exact_values(fixture: &Fixture) -> usize {
    // Arrange
    let controls = fixture.controls();
    // Act
    let result = fixture.build(&controls).expect("complete result");
    // Assert
    assert_eq!(result.columns(), fixture.columns);
    assert_eq!(result.rows(), fixture.expected);
    assert!(result.returns_rows());
    assert_eq!(result.command(), fixture.command);
    if fixture.complex {
        assert_eq!(result.postgres_array_text_columns(), &[0]);
        for row in 0..fixture.rows.len() {
            assert_eq!(result.real_nan_bits(row, 1), Some(NAN_BITS));
            assert_eq!(result.object_oid(row, 2), Some(42));
        }
    }
    let peak = controls.peak_query_memory_bytes();
    assert_eq!(
        controls.current_query_memory_bytes(),
        result.retained_bytes()
    );
    assert!(peak >= result.retained_bytes());
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    peak
}

fn should_admit_views_against_the_correct_owner(fixture: &Fixture, shared: bool) -> usize {
    // Arrange
    let source = Source::new(fixture, shared);
    let payload = source.result.retained_bytes();
    // Act
    let view = source.expose();
    let clone = view
        .try_clone_for_query(&source.reader)
        .expect("same tracker");
    // Assert
    assert!(view.shares_storage(&source.result));
    assert!(clone.shares_exposure(&view));
    let live = payload + view.exposure_storage_bytes();
    assert_eq!(source.reader.current_query_memory_bytes(), live);
    assert_eq!(
        view.admission().bytes(),
        if shared { live - payload } else { live }
    );
    assert_eq!(
        source.pool.current_bytes(),
        if shared { live } else { payload }
    );
    drop(view);
    let rows = clone.into_owned_rows();
    assert_eq!(rows.as_slice(), fixture.expected);
    assert_eq!(source.reader.current_query_memory_bytes(), live);
    drop(rows);
    assert_eq!(source.reader.current_query_memory_bytes(), 0);
    assert_eq!(source.pool.current_bytes(), payload);
    live
}

fn should_rebuild_only_changed_metadata(fixture: &Fixture) -> usize {
    // Arrange
    let source = Source::new(fixture, false);
    // Act
    let result = source.rebuild();
    // Assert
    assert!(!source.result.shares_storage(&result));
    assert_eq!(result.command(), "FETCH 128");
    assert_eq!(result.rows(), fixture.expected);
    assert_eq!(source.result.command(), fixture.command);
    assert_eq!(result.real_nan_bits(0, 1), Some(NAN_BITS));
    assert_eq!(result.object_oid(0, 2), Some(42));
    assert_eq!(result.postgres_array_text_columns(), &[0]);
    drop(result);
    assert_eq!(source.reader.current_query_memory_bytes(), 0);
    source.reader.peak_query_memory_bytes()
}

fn should_refuse_native_expansion_before_rendering(input: &[Value]) -> usize {
    // Arrange
    let controls = controls(4096);
    // Act
    let error = denied(&controls, input);
    // Assert
    let CassieError::ResourceLimit(message) = error else {
        panic!("expected memory limit")
    };
    let peak = controls.peak_query_memory_bytes();
    assert_eq!(
        message,
        format!(
            "query memory budget exceeded: {} > 4096",
            peak + 4 * (4096 + 16 + 1)
        )
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
    peak
}

fn should_interrupt_the_first_row() -> usize {
    // Arrange
    let controls = controls(BUDGET);
    // Act
    let error = canceled(&controls);
    // Assert
    assert!(matches!(error, CassieError::QueryCanceled));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    controls.peak_query_memory_bytes()
}

const NAN_BITS: u32 = 0x7fc0_0042;

#[derive(Clone, Copy)]
enum Shape {
    Mixed,
    Wide,
    Numeric,
    Temporal,
    Complex,
}

impl Shape {
    const ALL: [Self; 5] = [
        Self::Mixed,
        Self::Wide,
        Self::Numeric,
        Self::Temporal,
        Self::Complex,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Mixed => "runtime_plain_mixed",
            Self::Wide => "runtime_plain_wide",
            Self::Numeric => "runtime_typed_numeric",
            Self::Temporal => "runtime_typed_temporal",
            Self::Complex => "runtime_complex_result",
        }
    }

    fn columns(self) -> Vec<ColumnMeta> {
        let types = match self {
            Self::Mixed => vec![DataType::BigInt, DataType::Boolean, DataType::Text],
            Self::Wide => vec![DataType::Text; 24],
            Self::Numeric => vec![
                DataType::BigInt,
                DataType::Extended(ExtendedType::Numeric(None)),
            ],
            Self::Temporal => vec![
                DataType::Date,
                DataType::Extended(ExtendedType::TimestampTz { precision: None }),
            ],
            Self::Complex => vec![
                DataType::Array(Box::new(DataType::BigInt)),
                DataType::Extended(ExtendedType::Real),
                DataType::ObjectId(cassie_core::types::ObjectIdKind::RegClass),
                DataType::Jsonb,
            ],
        };
        types
            .iter()
            .enumerate()
            .map(|(index, ty)| ColumnMeta::from_data_type(format!("v{index}"), ty))
            .collect()
    }

    fn row(self, index: usize) -> (Vec<Value>, Vec<Value>) {
        let id = i64::try_from(index).expect("bounded id");
        match self {
            Self::Mixed => {
                let title = if index.is_multiple_of(4) {
                    Value::Null
                } else {
                    Value::String(format!("row-{id}"))
                };
                let values = vec![
                    Value::Int64(id),
                    Value::Bool(index.is_multiple_of(2)),
                    title,
                ];
                (values.clone(), values)
            }
            Self::Wide => {
                let values: Vec<_> = (0..24)
                    .map(|column| match (column + index) % 8 {
                        0..=3 => Value::Null,
                        4 => Value::String("雪".repeat(64)),
                        _ => Value::String(format!("{id}:{column}")),
                    })
                    .collect();
                (values.clone(), values)
            }
            Self::Numeric => {
                let text = if index.is_multiple_of(8) {
                    "-12345678901234567890.0012300"
                } else {
                    "42.50"
                };
                let input =
                    TypedValue::Numeric(numeric::parse_text(text).expect("numeric literal"));
                (
                    vec![Value::Int64(id), Value::Typed(input)],
                    vec![Value::Int64(id), Value::String(text.into())],
                )
            }
            Self::Temporal => (
                vec![
                    Value::Typed(TypedValue::Date(1)),
                    Value::Typed(TypedValue::TimestampTz(0)),
                ],
                vec![
                    Value::String("2000-01-02".into()),
                    Value::String("1999-12-31 19:00:00-05".into()),
                ],
            ),
            Self::Complex => {
                let array = Value::Array(
                    SqlArray::from_elements(vec![Value::Int64(id), Value::Null]).expect("array"),
                );
                let doc = Value::Json(serde_json::json!({"row":id,"extra":["é",true]}));
                let oid = Value::String("items".into());
                (
                    vec![
                        array.clone(),
                        Value::Typed(TypedValue::Real(f32::from_bits(NAN_BITS))),
                        oid.clone(),
                        doc.clone(),
                    ],
                    vec![array, Value::String("NaN".into()), oid, doc],
                )
            }
        }
    }
}

struct Fixture {
    columns: Vec<ColumnMeta>,
    rows: Vec<Vec<Value>>,
    expected: Vec<Vec<Value>>,
    command: String,
    temporal: bool,
    complex: bool,
}

impl Fixture {
    fn new(shape: Shape, size: usize) -> Self {
        let (rows, expected) = (0..size).map(|index| shape.row(index)).unzip();
        Self {
            columns: shape.columns(),
            rows,
            expected,
            command: format!("SELECT {size}"),
            temporal: matches!(shape, Shape::Temporal),
            complex: matches!(shape, Shape::Complex),
        }
    }

    fn controls(&self) -> QueryExecutionControls {
        let ctl = controls(BUDGET);
        if self.temporal {
            let session = TemporalSession {
                zone: cassie_core::types::extended::temporal::zone::lookup_zone("America/New_York")
                    .expect("zone"),
                ..TemporalSession::default()
            };
            ctl.install_temporal_session(Arc::new(session), false);
        }
        ctl
    }

    fn build(&self, controls: &QueryExecutionControls) -> Result<QueryResult, CassieError> {
        let mut builder = QueryResult::try_builder(controls)?;
        builder.set_returns_rows();
        for column in &self.columns {
            builder.try_push_column(column)?;
        }
        for row in &self.rows {
            builder.try_push_row(row)?;
        }
        if self.complex {
            builder.try_set_object_oids(2, vec![Some(42); self.rows.len()])?;
            builder.try_set_postgres_array_text_columns(&[0])?;
        }
        builder.try_set_command(&self.command)?;
        builder.finish()
    }
}

struct Source {
    pool: RequestMemory,
    result: QueryResult,
    reader: QueryExecutionControls,
}

impl Source {
    fn new(fixture: &Fixture, shared: bool) -> Self {
        let pool = RequestMemory::new(BUDGET);
        let borrower = || {
            QueryExecutionControls::with_memory(
                ExecutionSettings {
                    query_timeout_ms: 0,
                    query_memory_budget_bytes: BUDGET,
                    ..ExecutionSettings::default()
                },
                Instant::now(),
                QueryCancellationHandle::new(),
                RequestMemory::with_shared_budget(BUDGET, &pool),
            )
        };
        let result = fixture.build(&borrower()).expect("source result");
        let reader = if shared { borrower() } else { controls(BUDGET) };
        Self {
            pool,
            result,
            reader,
        }
    }
    fn expose(&self) -> QueryResult {
        self.result
            .try_clone_for_query(&self.reader)
            .expect("view admission")
    }
    fn rebuild(&self) -> QueryResult {
        self.result
            .try_with_command(&self.reader, "FETCH 128")
            .expect("updated command")
    }
}

fn denied(controls: &QueryExecutionControls, input: &[Value]) -> CassieError {
    let mut builder = QueryResult::try_builder(controls).expect("owner fits");
    builder
        .try_push_row(input)
        .expect_err("wide numeric rendering must be refused")
}

fn canceled(controls: &QueryExecutionControls) -> CassieError {
    let token = QueryCancellationHandle::new();
    let active = QueryExecutionControls::with_memory(
        ExecutionSettings {
            query_timeout_ms: 0,
            query_memory_budget_bytes: BUDGET,
            ..ExecutionSettings::default()
        },
        Instant::now(),
        token.clone(),
        controls.request_memory().clone(),
    );
    let mut builder = QueryResult::try_builder(&active).expect("owner fits");
    token.cancel();
    builder
        .try_push_row(&[Value::Int64(42)])
        .expect_err("canceled")
}

fn materialize(runner: &mut CassieStressRunner, shape: Shape, size: usize) {
    let Some(sample) = Sample::enabled(runner, shape.name(), size, OperationUnit::ResultRow) else {
        return;
    };
    let fixture = Fixture::new(shape, size);
    let peak = should_publish_exact_values(&fixture);
    let measured = fixture.controls();
    assert_eq!(measured.peak_query_memory_bytes(), 0);
    let case = sample
        .ready()
        .parameter("columns", fixture.columns.len().to_string());
    runner.measure_counted_batch_with_peak(
        case,
        1024 / size,
        || {
            let result = black_box(black_box(&fixture).build(&measured).expect("publish"));
            u64::try_from(result.row_count()).expect("bounded row count")
        },
        || measured.peak_query_memory_bytes(),
    );
    assert_eq!(measured.peak_query_memory_bytes(), peak);
    assert_eq!(measured.current_query_memory_bytes(), 0);
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for shape in Shape::ALL {
        for size in [8, 128, 1024] {
            materialize(runner, shape, size);
        }
    }
    for (name, shared) in [
        ("runtime_exposure_shared", true),
        ("runtime_exposure_foreign", false),
    ] {
        let Some(sample) = Sample::enabled(runner, name, 128, OperationUnit::Batch) else {
            continue;
        };
        let fixture = Fixture::new(Shape::Mixed, 128);
        let peak = should_admit_views_against_the_correct_owner(&fixture, shared);
        let source = Source::new(&fixture, shared);
        sample.batch(runner, 2048, &source.reader, peak, || {
            source.expose().into_owned_rows()
        });
        assert_eq!(source.pool.current_bytes(), source.result.retained_bytes());
    }
    if let Some(sample) =
        Sample::enabled(runner, "runtime_rebuild_result", 128, OperationUnit::Batch)
    {
        let fixture = Fixture::new(Shape::Complex, 128);
        let peak = should_rebuild_only_changed_metadata(&fixture);
        let source = Source::new(&fixture, false);
        sample.batch(runner, 8, &source.reader, peak, || source.rebuild());
    }
    if let Some(sample) = Sample::enabled(runner, "runtime_typed_denied", 1, OperationUnit::Batch) {
        let input = [Value::Typed(TypedValue::Numeric(
            numeric::parse_text("1e-4096").expect("numeric"),
        ))];
        let peak = should_refuse_native_expansion_before_rendering(&input);
        let measured = controls(4096);
        sample.batch(runner, 1024, &measured, peak, || {
            denied(&measured, black_box(&input))
        });
    }
    if let Some(sample) =
        Sample::enabled(runner, "runtime_result_canceled", 1, OperationUnit::Batch)
    {
        let peak = should_interrupt_the_first_row();
        let measured = controls(BUDGET);
        sample.batch(runner, 256, &measured, peak, || canceled(&measured));
    }
}
