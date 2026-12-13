//! Tier 1 decode kernels over realistic Sales fact rows.
//!
//! Each kernel reads `day_id` and `net_cents` from one stored row and folds the
//! quarter-filtered sum, the inner loop of `quarter_fact_scan`. Every kernel is
//! checked against an independent oracle before it is timed.

use std::collections::HashSet;

use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_storage::row_blob::{
    decode_projected_row_with_aliases, decode_row, encode_row, RowBlobField, RowBlobRecord,
    RowDecodePlan, RowSchema, TYPE_I64,
};
use serde_json::{Map, Value};

/// Rows in the generated fact table, matching the comparison's `sales_line` size.
pub const ROWS: usize = 12_000;
const FIELDS: [&str; 9] = [
    "id",
    "day_id",
    "region_id",
    "product_id",
    "units",
    "gross_cents",
    "discount_cents",
    "net_cents",
    "channel",
];
const CHANNELS: [&str; 4] = ["web", "store", "partner", "phone"];
const QUARTER: (i64, i64) = (20_250_401, 20_250_630);

pub struct SalesRows {
    schema: RowSchema,
    projection: HashSet<String>,
    plan: RowDecodePlan,
    day_id: u32,
    net_cents: u32,
    rows: Vec<Vec<u8>>,
    expected: Vec<(i64, i64)>,
}

impl SalesRows {
    #[must_use]
    pub fn generate() -> Self {
        let schema = RowSchema::from_schema(&Schema {
            fields: FIELDS
                .iter()
                .map(|name| FieldSchema {
                    name: (*name).to_owned(),
                    data_type: if *name == "channel" {
                        DataType::Text
                    } else {
                        DataType::Int
                    },
                    nullable: false,
                })
                .collect(),
        });
        let field_id = |name: &str| {
            schema
                .fields
                .iter()
                .find(|field| field.name == name)
                .expect("generated field")
                .field_id
        };
        let mut random = SplitMix64(42);
        let mut rows = Vec::with_capacity(ROWS);
        let mut expected = Vec::with_capacity(ROWS);
        for id in 0..ROWS {
            let month = 1 + random.below(12);
            let day = 1 + random.below(28);
            let day_id = 20_250_000 + month * 100 + day;
            let units = 1 + random.below(20);
            let gross = units * (500 + random.below(9_500));
            let discount = random.below(gross / 5 + 1);
            let net = gross - discount;
            let values = [
                Value::from(id),
                Value::from(day_id),
                Value::from(1 + random.below(8)),
                Value::from(1 + random.below(200)),
                Value::from(units),
                Value::from(gross),
                Value::from(discount),
                Value::from(net),
                Value::from(CHANNELS[usize::try_from(random.below(4)).expect("channel")]),
            ];
            let document: Map<String, Value> = FIELDS
                .iter()
                .map(|name| (*name).to_owned())
                .zip(values)
                .collect();
            rows.push(encode_row(&schema, &Value::Object(document)).expect("encode Sales row"));
            expected.push((
                i64::try_from(day_id).expect("day"),
                i64::try_from(net).expect("net"),
            ));
        }
        let projection: HashSet<String> = ["day_id", "net_cents"].map(str::to_owned).into();
        let sales = Self {
            day_id: field_id("day_id"),
            net_cents: field_id("net_cents"),
            plan: RowDecodePlan::new(&schema, Some(&projection), true),
            projection,
            schema,
            rows,
            expected,
        };
        sales.verify();
        sales
    }

    #[must_use]
    pub fn encoded_bytes(&self) -> usize {
        self.rows.iter().map(Vec::len).sum()
    }

    /// Today's scan path: a projected JSON document per row, then typed reads.
    #[must_use]
    pub fn fold_projected_document(&self, start: usize, rows: usize) -> (i64, u64) {
        self.fold(start, rows, |row| {
            let document =
                decode_projected_row_with_aliases(&self.schema, row, &self.projection, json)
                    .expect("decode projected Sales row");
            (int(&document, "day_id"), int(&document, "net_cents"))
        })
    }

    /// The same projected document with names resolved once per scan.
    #[must_use]
    pub fn fold_planned_document(&self, start: usize, rows: usize) -> (i64, u64) {
        self.fold(start, rows, |row| {
            let document = self
                .plan
                .decode(row, &json)
                .expect("decode planned Sales row");
            (int(&document, "day_id"), int(&document, "net_cents"))
        })
    }

    /// Full JSON document per row.
    #[must_use]
    pub fn fold_full_document(&self, start: usize, rows: usize) -> (i64, u64) {
        self.fold(start, rows, |row| {
            let document = decode_row(&self.schema, row, json).expect("decode Sales row");
            (int(&document, "day_id"), int(&document, "net_cents"))
        })
    }

    /// Production record parser and field lookup, no document.
    #[must_use]
    pub fn fold_record_fields(&self, start: usize, rows: usize) -> (i64, u64) {
        self.fold(start, rows, |row| {
            let record = RowBlobRecord::parse(row).expect("parse Sales row");
            (
                record_int(&record, self.day_id),
                record_int(&record, self.net_cents),
            )
        })
    }

    fn fold(&self, start: usize, rows: usize, read: impl Fn(&[u8]) -> (i64, i64)) -> (i64, u64) {
        let mut sum = 0_i64;
        let mut count = 0_u64;
        for row in &self.rows[start..start + rows] {
            let (day, net) = read(std::hint::black_box(row.as_slice()));
            if (QUARTER.0..=QUARTER.1).contains(&day) {
                sum += net;
                count += 1;
            }
        }
        (sum, count)
    }

    fn oracle(&self) -> (i64, u64) {
        self.expected
            .iter()
            .filter(|(day, _)| (QUARTER.0..=QUARTER.1).contains(day))
            .fold((0, 0), |(sum, count), (_, net)| (sum + net, count + 1))
    }

    fn verify(&self) {
        let expected = self.oracle();
        assert!(expected.1 > 0, "the quarter filter must select rows");
        assert_eq!(self.fold_projected_document(0, ROWS), expected);
        assert_eq!(self.fold_planned_document(0, ROWS), expected);
        assert_eq!(self.fold_full_document(0, ROWS), expected);
        assert_eq!(self.fold_record_fields(0, ROWS), expected);
    }
}

fn json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(bytes)
}

fn int(document: &Value, name: &str) -> i64 {
    document
        .get(name)
        .and_then(Value::as_i64)
        .expect("non-null Sales integer")
}

fn record_int(record: &RowBlobRecord<'_>, field_id: u32) -> i64 {
    match record.field(field_id).expect("valid Sales field") {
        Some(RowBlobField::Encoded {
            type_tag: TYPE_I64,
            bytes,
        }) => i64::from_be_bytes(bytes.try_into().expect("eight byte integer")),
        other => panic!("unexpected Sales field {other:?}"),
    }
}

/// Deterministic generator so every run and machine measures identical rows.
struct SplitMix64(u64);

impl SplitMix64 {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % bound
    }
}
