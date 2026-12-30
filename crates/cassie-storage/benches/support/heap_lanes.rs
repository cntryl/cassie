//! Heap tables for the typed-lane scan: each case reads a whole table through
//! `MidgeRowCursor::try_next_lanes`, so a sample covers the Midge cursor, the
//! per-row key check and the row-blob lane decode, and nothing above storage.
//!
//! Cases vary one thing at a time: the stored width (8 or 32 fields), how many
//! fields are selected, their type, and NULL density. Cost per row, compared
//! across cases, separates the per-row floor from the per-field decode cost.

use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_storage::adapter::{Midge, RowDecode, StorageRequestContext};
use serde_json::{Map, Value};

pub const ROWS: usize = 2_048;
const PAGE_ROWS: usize = 1_024;
const BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// A stored table and the fields a case selects from it.
pub struct LaneCase {
    pub scale: &'static str,
    pub table: &'static str,
    pub fields: &'static [&'static str],
}

pub const CASES: &[LaneCase] = &[
    LaneCase {
        scale: "w8_bigint_1",
        table: "wide8",
        fields: &["b1"],
    },
    LaneCase {
        scale: "w8_bigint_2",
        table: "wide8",
        fields: &["b1", "b2"],
    },
    LaneCase {
        scale: "w8_text_2",
        table: "wide8",
        fields: &["t1", "t2"],
    },
    LaneCase {
        scale: "w8_date_2",
        table: "wide8",
        fields: &["d1", "d2"],
    },
    LaneCase {
        scale: "w8_nullable_2",
        table: "wide8",
        fields: &["n1", "n2"],
    },
    LaneCase {
        scale: "w8_all_8",
        table: "wide8",
        fields: &["b1", "b2", "t1", "t2", "d1", "d2", "n1", "n2"],
    },
    LaneCase {
        scale: "w32_bigint_1",
        table: "wide32",
        fields: &["c01"],
    },
    LaneCase {
        scale: "w32_bigint_4",
        table: "wide32",
        fields: &["c01", "c02", "c03", "c04"],
    },
];

const WIDE8: &[(&str, DataType)] = &[
    ("b1", DataType::BigInt),
    ("b2", DataType::BigInt),
    ("t1", DataType::Text),
    ("t2", DataType::Text),
    ("d1", DataType::Date),
    ("d2", DataType::Date),
    ("n1", DataType::BigInt),
    ("n2", DataType::BigInt),
];

/// The two tables every case reads.
pub struct HeapLanes {
    midge: Midge,
}

impl HeapLanes {
    pub fn generate() -> Self {
        let midge = open_fixture();
        let wide32 = (1..=32)
            .map(|column| (format!("c{column:02}"), DataType::BigInt))
            .collect::<Vec<_>>();
        create_wide8(&midge);
        create(&midge, "wide32", wide32.iter().cloned());
        for row in 0..ROWS {
            insert_wide8(&midge, row);
            let mut document = Map::new();
            for (name, _) in &wide32 {
                document.insert(name.clone(), Value::from(row_value(row)));
            }
            midge
                .put_document("wide32", Some(row_id(row)), Value::Object(document))
                .expect("wide32 row");
        }
        Self { midge }
    }

    /// Reads every row of the case's table as lanes; returns the rows read.
    ///
    /// # Panics
    /// Panics when the cursor declines lanes or reads a different row count,
    /// so a case never silently measures the document path.
    pub fn scan(&self, case: &LaneCase) -> u64 {
        let cancellation = RequestCancellation::new();
        let memory = RequestMemory::new(BUDGET_BYTES);
        let controls =
            StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
        let mut cursor = self
            .midge
            .open_row_cursor(
                case.table,
                RowDecode::ProjectedHistorical(
                    case.fields
                        .iter()
                        .map(|field| (*field).to_owned())
                        .collect(),
                ),
            )
            .expect("open lane cursor")
            .expect("heap cursor");
        let mut rows = 0;
        loop {
            let page = cursor
                .try_next_lanes(&self.midge, PAGE_ROWS, &controls)
                .expect("read lanes")
                .expect("every benchmark row is lane-eligible");
            if page.rows() == 0 {
                break;
            }
            rows += page.rows();
            std::hint::black_box(page.lanes());
        }
        assert_eq!(rows, ROWS, "{} read every row", case.scale);
        u64::try_from(rows).expect("row count fits u64")
    }
}

#[cfg(target_os = "linux")]
pub(super) fn wide8_fixture() -> Midge {
    let midge = open_fixture();
    create_wide8(&midge);
    for row in 0..ROWS {
        insert_wide8(&midge, row);
    }
    midge
}

fn open_fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("open benchmark Midge");
    midge.ensure_families_ready().expect("benchmark families");
    midge
}

fn create_wide8(midge: &Midge) {
    create(
        midge,
        "wide8",
        WIDE8.iter().map(|(n, t)| ((*n).to_owned(), t.clone())),
    );
}

fn insert_wide8(midge: &Midge, row: usize) {
    midge
        .put_document("wide8", Some(row_id(row)), wide8_row(row))
        .expect("wide8 row");
}

fn create(midge: &Midge, table: &str, fields: impl Iterator<Item = (String, DataType)>) {
    let fields = fields
        .map(|(name, data_type)| FieldSchema {
            name,
            data_type,
            nullable: true,
        })
        .collect();
    midge
        .create_collection(table, Schema { fields })
        .expect("create benchmark heap");
}

pub(super) fn row_id(row: usize) -> String {
    format!("{row:06}")
}

pub(super) fn row_value(row: usize) -> i64 {
    i64::try_from(row).expect("row fits i64") * 7 - 40_000
}

fn wide8_row(row: usize) -> Value {
    let value = row_value(row);
    // Every tenth row holds NULL in the nullable fields.
    let nullable = if row.is_multiple_of(10) {
        Value::Null
    } else {
        Value::from(value)
    };
    let day = |offset: usize| {
        let day = (row + offset) % 365;
        let month = day / 31 + 1;
        format!("2025-{month:02}-{:02}", day % 28 + 1)
    };
    serde_json::json!({
        "b1": value,
        "b2": value / 3,
        "t1": format!("region-{:02}", row % 12),
        "t2": format!("sku-{:05}", row % 4_000),
        "d1": day(0),
        "d2": day(17),
        "n1": nullable.clone(),
        "n2": nullable,
    })
}
