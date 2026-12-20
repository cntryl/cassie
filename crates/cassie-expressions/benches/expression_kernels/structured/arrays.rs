use std::cmp::Ordering;
use std::mem::size_of;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::types::{ArrayDimension, DataType, SqlArray, Value};
use cassie_expressions::values::{array, primitive_copy, semantic};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};

use super::{controls, oracles, BUDGET};
use crate::{kernel_case, measure_kernel};

pub(super) fn run(runner: &mut CassieStressRunner) {
    text(runner);
    measure_kernel(
        runner,
        kernel_case(
            "sql_array_compare_bounds",
            "array-order",
            OperationUnit::Comparison,
        ),
        8,
        || std::array::from_fn(bound_order),
        |(left, right)| semantic::compare_values(left, right),
    );

    measure_kernel(
        runner,
        kernel_case(
            "sql_array_primitive_copy",
            "primitive-arrays",
            OperationUnit::Operation,
        ),
        4,
        || std::array::from_fn(primitive_source),
        |fixture| {
            let owned = primitive_copy::copy_primitive_array(
                &fixture.array,
                &fixture.source,
                &fixture.controls,
                |_| {},
            )
            .expect("admitted primitive array copy")
            .expect("primitive values");
            let (array, memory) = owned.into_parts();
            PrimitiveCopy {
                array,
                retained: memory.bytes(),
                _memory: Some(memory),
            }
        },
    );
}

fn text(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case(
            "sql_array_text_quoted",
            "quoted-array",
            OperationUnit::Operation,
        ),
        8,
        || std::array::from_fn(oracles::quoted_array),
        |input| parse(input, &DataType::Text),
    );

    measure_kernel(
        runner,
        kernel_case(
            "sql_array_text_multidimensional",
            "bounded-array",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                oracles::bounded_array(i32::try_from(index).expect("variant fits"))
            })
        },
        |input| parse(input, &DataType::Int),
    );
}

fn parse(input: &str, kind: &DataType) -> SqlArray {
    array::parse_sql_text_array(input, kind, |_: &str| {
        unreachable!("benchmark does not decode bytea")
    })
    .expect("valid SQL array literal")
    .into_sql_array(kind)
    .expect("typed SQL array")
}

fn bound_order(index: usize) -> ((Value, Value), Ordering) {
    let offset = i32::try_from(index).expect("variant fits");
    let build = |lower_bound| {
        Value::Array(
            SqlArray::new(
                vec![ArrayDimension {
                    length: 2,
                    lower_bound,
                }],
                vec![Value::Int64(i64::from(offset)), Value::Null],
            )
            .expect("bound comparison fixture"),
        )
    };
    let lower = offset - 5;
    let (other, expected) = match index % 3 {
        0 => (lower, Ordering::Equal),
        1 => (lower + 1, Ordering::Less),
        _ => (lower - 1, Ordering::Greater),
    };
    ((build(lower), build(other)), expected)
}

struct PrimitiveFixture {
    array: SqlArray,
    source: QueryMemoryReservation,
    controls: QueryExecutionControls,
}

#[derive(Debug)]
struct PrimitiveCopy {
    array: SqlArray,
    retained: usize,
    _memory: Option<QueryMemoryReservation>,
}

impl PartialEq for PrimitiveCopy {
    fn eq(&self, other: &Self) -> bool {
        self.array == other.array && self.retained == other.retained
    }
}

fn primitive_source(index: usize) -> (PrimitiveFixture, PrimitiveCopy) {
    let length = 16 + index * 8;
    let offset = i32::try_from(index).expect("variant fits");
    let controls = controls(BUDGET);
    let retained = 2 * size_of::<ArrayDimension>() + length * size_of::<Value>();
    let array = SqlArray::new(
        vec![
            ArrayDimension {
                length: 2,
                lower_bound: -2,
            },
            ArrayDimension {
                length: i32::try_from(length / 2).expect("inner dimension fits"),
                lower_bound: offset,
            },
        ],
        (0..length)
            .map(|value| {
                if value.is_multiple_of(5) {
                    Value::Null
                } else {
                    Value::Int64(i64::try_from(value).expect("element fits"))
                }
            })
            .collect(),
    )
    .expect("fixed-size primitive 2D array");
    let expected = PrimitiveCopy {
        array: array.clone(),
        retained,
        _memory: None,
    };
    let fixture = PrimitiveFixture {
        array,
        source: controls
            .reserve_query_memory(retained)
            .expect("admitted source array"),
        controls,
    };
    (fixture, expected)
}
