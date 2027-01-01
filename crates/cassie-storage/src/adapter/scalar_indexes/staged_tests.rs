//! A scan with staged rows answers as if those rows had been written.

use std::collections::BTreeMap;
use std::ops::Bound;

use cassie_core::types::packed_document::PackedDocument;
use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::{json, Value};

use super::super::{IndexMeta, Midge, ScalarIndexBound, ScalarIndexScanRequest};
use super::{StagedIndexRow, StagedIndexRows};
use crate::adapter::request_test_support::TestRequest;
use crate::catalog::IndexKind;
use crate::key_codec::{append_index_entry_id, append_scalar_value};

/// Changed rows by id; `None` is a deleted one.
type Changes = BTreeMap<String, Option<Value>>;

struct StagedRows {
    changes: BTreeMap<String, Option<PackedDocument>>,
    by_key: BTreeMap<Vec<u8>, String>,
}

impl StagedRows {
    fn new(changes: Changes) -> Self {
        let by_key = changes
            .iter()
            .filter_map(|(id, change)| {
                let row = change.as_ref()?;
                let mut key = Vec::new();
                for column in ["kind", "n"] {
                    let value = row.get(column).filter(|value| !value.is_null())?;
                    append_scalar_value(&mut key, value).expect("key value");
                }
                append_index_entry_id(&mut key, id);
                Some((key, id.clone()))
            })
            .collect();
        let pack = |change: Value| PackedDocument::pack(&change).expect("packed row");
        let changes = changes
            .into_iter()
            .map(|(id, change)| (id, change.map(pack)))
            .collect();
        Self { changes, by_key }
    }
}

impl StagedIndexRows for StagedRows {
    fn hides(&self, id: &str) -> bool {
        self.changes.contains_key(id)
    }

    fn between<'a>(
        &'a self,
        start: &[u8],
        end: Option<&[u8]>,
        reverse: bool,
    ) -> Box<dyn Iterator<Item = StagedIndexRow<'a>> + 'a> {
        let end = end.map_or(Bound::Unbounded, Bound::Excluded);
        let rows = self
            .by_key
            .range::<[u8], _>((Bound::Included(start), end))
            .map(|(key, id)| StagedIndexRow {
                key,
                payload: self.changes[id].as_ref().expect("keyed row"),
            });
        if reverse {
            Box::new(rows.rev())
        } else {
            Box::new(rows)
        }
    }
}

fn table(midge: &Midge, collection: &str, rows: &Changes) -> IndexMeta {
    let field = |name: &str, data_type| FieldSchema {
        name: name.into(),
        data_type,
        nullable: true,
    };
    let schema = Schema {
        fields: vec![
            field("kind", DataType::Text),
            field("n", DataType::Int),
            field("note", DataType::Text),
        ],
    };
    midge
        .create_collection(collection, schema)
        .expect("collection");
    midge
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: midge.canonical_collection_name(collection),
            name: "by_kind".into(),
            field: "kind".into(),
            fields: vec!["kind".into(), "n".into()],
            expressions: Vec::new(),
            include_fields: vec!["note".into()],
            predicate: None,
            kind: IndexKind::Scalar,
            unique: false,
            options: BTreeMap::new(),
        })
        .expect("index");
    write(midge, collection, rows);
    midge
        .get_index(collection, "by_kind")
        .expect("read index")
        .expect("stored index")
}

fn write(midge: &Midge, collection: &str, rows: &Changes) {
    for (id, change) in rows {
        match change {
            Some(row) => midge
                .put_document(collection, Some(id.clone()), row.clone())
                .map(drop),
            None => midge.delete_document(collection, id).map(drop),
        }
        .expect("write row");
    }
}

fn row(kind: &str, n: Option<i64>, note: &str) -> Value {
    json!({"kind": kind, "n": n, "note": note})
}

fn stored_rows() -> Changes {
    (0..24)
        .map(|n| {
            let kind = ["a", "b", "c"][usize::try_from(n % 3).expect("kind")];
            (format!("r{n:02}"), Some(row(kind, Some(n / 2), "stored")))
        })
        .collect()
}

fn staged_changes() -> Changes {
    Changes::from([
        ("r00".into(), None),
        ("r01".into(), Some(row("b", Some(100), "moved to the end"))),
        (
            "r04".into(),
            Some(row("a", Some(2), "moved to another prefix")),
        ),
        ("r06".into(), Some(row("a", Some(3), "same key"))),
        ("r09".into(), Some(row("a", None, "no longer indexed"))),
        ("r23".into(), None),
        ("s01".into(), Some(row("a", Some(-5), "new first row"))),
        (
            "s02".into(),
            Some(row("a", Some(3), "new row, equal values")),
        ),
        ("s03".into(), Some(row("bb", Some(1), "new prefix"))),
        ("s04".into(), None),
    ])
}

fn requests() -> Vec<ScalarIndexScanRequest> {
    let bound = |value: i64, inclusive| {
        Some(ScalarIndexBound {
            value: json!(value),
            inclusive,
        })
    };
    let ranges = [
        (None, None),
        (bound(2, true), bound(9, true)),
        (bound(2, false), bound(9, false)),
        (bound(3, true), None),
        (None, bound(3, false)),
        (bound(50, true), None),
    ];
    let mut requests = Vec::new();
    for prefix in [vec![], vec!["a"], vec!["b"], vec!["bb"], vec!["none"]] {
        for (lower_bound, upper_bound) in &ranges {
            if prefix.is_empty() && (lower_bound.is_some() || upper_bound.is_some()) {
                continue;
            }
            for reverse in [false, true] {
                for limit in [None, Some(0), Some(1), Some(4), Some(1000)] {
                    requests.push(ScalarIndexScanRequest {
                        equality_prefix: prefix.iter().map(|kind| json!(kind)).collect(),
                        lower_bound: lower_bound.clone(),
                        upper_bound: upper_bound.clone(),
                        reverse,
                        limit,
                    });
                }
            }
        }
    }
    requests
}

fn hits(
    midge: &Midge,
    index: &IndexMeta,
    request: &ScalarIndexScanRequest,
    staged: Option<&dyn StagedIndexRows>,
) -> Vec<(String, Value)> {
    let owner = TestRequest::default();
    let (hits, _memory) = midge
        .scan_scalar_index_with_staged(index, request, staged, &owner.context())
        .expect("index scan")
        .into_parts();
    hits.into_iter()
        .map(|hit| (hit.id, Value::Object(hit.fields)))
        .collect()
}

#[test]
fn should_scan_staged_rows_as_if_they_were_written() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let merged = table(&midge, "merged", &stored_rows());
    let written = table(&midge, "written", &stored_rows());
    write(&midge, "written", &staged_changes());
    let staged = StagedRows::new(staged_changes());
    let requests = requests();

    // Act
    let answers = requests
        .iter()
        .map(|request| {
            (
                hits(&midge, &merged, request, Some(&staged)),
                hits(&midge, &written, request, None),
            )
        })
        .collect::<Vec<_>>();

    // Assert
    for (request, (actual, expected)) in requests.iter().zip(&answers) {
        assert_eq!(actual, expected, "{request:?}");
    }
    assert!(answers.iter().any(|(actual, _)| actual.len() > 20));
}

#[test]
fn should_stop_reading_stored_entries_once_the_merged_limit_is_reached() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let index = table(&midge, "limited", &stored_rows());
    let staged = StagedRows::new(staged_changes());
    let request = ScalarIndexScanRequest {
        limit: Some(2),
        ..ScalarIndexScanRequest::default()
    };
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    let found = hits(&midge, &index, &request, Some(&staged));
    let entries = midge.query_scan_entries_for_diagnostics() - before;

    // Assert
    let ids = found.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>();
    assert_eq!(ids, ["s01", "r03"]);
    assert_eq!(entries, 2, "the hidden first entry and the second hit");
}
