use std::collections::BTreeMap;

use super::super::super::{PersistedFulltextCandidateSet, PersistedFulltextDocumentStats};
use super::{CassieError, VALUES_READ, VALUE_READ_CALLS};
use crate::adapter::documents::SINGLE_ROWS;
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{IndexMeta, Midge, StorageFamily};
use crate::catalog::{CollectionMeta, CollectionStorageMode, IndexKind};
use cassie_core::types::{DataType, FieldSchema, Schema};

const TABLE: &str = "postgres.public.articles";
const INDEX: &str = "articles_body";
const TERM: &str = "shared";
const ROWS: usize = 300;

type Scored = Vec<(String, PersistedFulltextDocumentStats)>;

fn id(row: usize) -> String {
    format!("row-{row:03}")
}

/// `ROWS` documents that hold `TERM` and a word of their own.
fn fixture() -> Midge {
    fixture_of(CollectionStorageMode::RowStore, |row| {
        format!("{TERM} {} word{row}", "filler ".repeat(row % 7))
    })
}

fn fixture_of(mode: CollectionStorageMode, body: impl Fn(usize) -> String) -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory store");
    midge.ensure_families_ready().expect("families");
    midge.create_namespace("postgres.public").expect("schema");
    let fields = vec![FieldSchema {
        name: "body".to_owned(),
        data_type: DataType::Text,
        nullable: true,
    }];
    let mut meta = CollectionMeta::new(TABLE, None);
    meta.storage_mode = mode;
    midge
        .create_collection_with_meta(TABLE, &Schema { fields }, &meta)
        .expect("table");
    let rows = (0..ROWS).map(|row| (Some(id(row)), serde_json::json!({ "body": body(row) })));
    midge
        .put_documents(TABLE, rows.collect())
        .expect("documents");
    let index = IndexMeta {
        definition_semantics_version: 0,
        collection: TABLE.to_owned(),
        name: INDEX.to_owned(),
        field: "body".to_owned(),
        fields: vec!["body".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::FullText,
        unique: false,
        options: BTreeMap::new(),
    };
    midge.put_index(&index).expect("index definition");
    let index = midge.get_index(TABLE, INDEX).expect("read index");
    midge
        .rebuild_fulltext_index_for_index(&index.expect("index"))
        .expect("postings");
    midge
}

fn candidates(
    midge: &Midge,
    request: &TestRequest,
) -> Result<PersistedFulltextCandidateSet, CassieError> {
    let terms = [TERM.to_owned()];
    let context = request.context();
    let found = midge.fulltext_candidate_set_with_request(TABLE, INDEX, &terms, &context)?;
    Ok(found.into_parts().0)
}

fn visited(midge: &Midge, request: &TestRequest) -> Result<Scored, CassieError> {
    let mut found = Vec::new();
    midge.visit_fulltext_term_with_request::<CassieError>(
        TABLE,
        INDEX,
        TERM,
        &request.context(),
        |_, id, stats| {
            found.push((id.to_owned(), stats.clone()));
            Ok(())
        },
    )?;
    Ok(found)
}

/// Runs `read` with one value for each storage call.
fn singly<T>(read: impl FnOnce() -> T) -> T {
    SINGLE_ROWS.set(true);
    let result = read();
    SINGLE_ROWS.set(false);
    result
}

#[test]
fn should_read_the_values_of_search_candidates_together() {
    // Arrange
    let midge = fixture();
    let request = TestRequest::default();
    let expected = singly(|| candidates(&midge, &request)).expect("single reads");
    let single_calls = VALUE_READ_CALLS.take();

    // Act
    let found = candidates(&midge, &request).expect("batch reads");
    let calls = VALUE_READ_CALLS.take();

    // Assert
    assert_eq!(found, expected);
    assert_eq!(found.document_stats.len(), ROWS);
    assert_eq!(single_calls, 2 * ROWS);
    assert!((2..=12).contains(&calls), "{calls} calls for {ROWS} rows");
    assert_eq!(request.current_query_memory_bytes(), 0);
}

#[test]
fn should_read_the_values_of_a_ranked_term_together() {
    // Arrange
    let midge = fixture();
    let request = TestRequest::default();
    let expected = singly(|| visited(&midge, &request)).expect("single reads");
    let single_calls = VALUE_READ_CALLS.take();

    // Act
    let found = visited(&midge, &request).expect("batch reads");
    let calls = VALUE_READ_CALLS.take();

    // Assert
    assert_eq!(found, expected);
    assert_eq!(found.len(), ROWS);
    assert_eq!(single_calls, 2 * ROWS);
    assert!((2..=16).contains(&calls), "{calls} calls for {ROWS} rows");
    assert_eq!(request.current_query_memory_bytes(), 0);
}

#[test]
fn should_search_within_the_same_memory_budgets_as_single_reads() {
    // Arrange
    let midge = fixture();
    let budgets = (0..60).map(|step| 1_000 + step * 6_000);

    // Act
    let outcomes = budgets
        .map(|budget| {
            let request = TestRequest::with_budget(budget);
            let single = singly(|| (candidates(&midge, &request), visited(&midge, &request)));
            let batched = (candidates(&midge, &request), visited(&midge, &request));
            let left = request.current_query_memory_bytes();
            let peak = request.peak_query_memory_bytes();
            (budget, single, batched, left, peak)
        })
        .collect::<Vec<_>>();

    // Assert
    let admitted = outcomes.iter().filter(|outcome| outcome.1 .0.is_ok());
    assert!((1..outcomes.len()).contains(&admitted.count()));
    for (budget, single, batched, left, peak) in outcomes {
        assert_eq!(single.0.ok(), batched.0.ok(), "candidates in {budget}");
        assert_eq!(single.1.ok(), batched.1.ok(), "ranked term in {budget}");
        assert_eq!(left, 0, "memory left in {budget}");
        assert!(peak <= budget, "{peak} bytes in {budget}");
    }
}

#[test]
fn should_accept_candidate_rows_under_the_old_key() {
    // Arrange
    let midge = fixture();
    let relation = midge.row_schema(TABLE).expect("schema").relation_id;
    for row in [0, 100, 299] {
        let key = Midge::row_key(relation, &id(row));
        let raw = midge.raw_get(StorageFamily::Data, &key).expect("read");
        midge
            .raw_put(
                StorageFamily::Data,
                &Midge::doc_key(TABLE, &id(row)),
                &raw.expect("row"),
            )
            .expect("old key");
        midge
            .raw_delete(StorageFamily::Data, &key)
            .expect("remove the new key");
    }
    let request = TestRequest::default();

    // Act
    let found = candidates(&midge, &request).expect("candidates");
    let ranked = visited(&midge, &request).expect("ranked term");

    // Assert
    assert_eq!(found.document_stats.len(), ROWS);
    assert_eq!(ranked.len(), ROWS);
}

#[test]
fn should_report_a_candidate_without_a_row_when_reading_ahead() {
    // Arrange
    let midge = fixture();
    let relation = midge.row_schema(TABLE).expect("schema").relation_id;
    midge
        .raw_delete(StorageFamily::Data, &Midge::row_key(relation, &id(150)))
        .expect("remove a row");
    let request = TestRequest::default();

    // Act
    let errors = [
        candidates(&midge, &request).map(drop),
        visited(&midge, &request).map(drop),
    ];

    // Assert
    for error in errors {
        let error = error.expect_err("missing row").to_string();
        assert!(error.contains("missing_candidate_row"), "{error}");
    }
}

#[test]
fn should_report_missing_document_statistics_when_reading_ahead() {
    // Arrange
    let midge = fixture();
    let index = midge.get_index(TABLE, INDEX).expect("read index");
    let (relation, index) =
        Midge::fulltext_storage_ids(&index.expect("index")).expect("storage ids");
    let key = Midge::fulltext_document_stats_key(relation, index, &id(150));
    midge
        .raw_delete(StorageFamily::Data, &key)
        .expect("remove statistics");
    let request = TestRequest::default();

    // Act
    let errors = [
        candidates(&midge, &request).map(drop),
        visited(&midge, &request).map(drop),
    ];

    // Assert
    for error in errors {
        let error = error.expect_err("missing statistics").to_string();
        assert!(error.contains("missing-document-stats"), "{error}");
    }
}

/// The smallest budget, in bytes, with which `search` succeeds.
fn smallest_budget(search: impl Fn(&TestRequest) -> bool) -> usize {
    let (mut refused, mut admitted) = (0, 8 * 1024 * 1024);
    while admitted - refused > 1 {
        let budget = usize::midpoint(refused, admitted);
        if search(&TestRequest::with_budget(budget)) {
            admitted = budget;
        } else {
            refused = budget;
        }
    }
    admitted
}

#[test]
fn should_need_no_more_memory_than_single_reads_for_a_document_of_many_words() {
    // Arrange
    let words = (0..300).map(|word| format!("word{word}"));
    let words = words.collect::<Vec<_>>().join(" ");
    let fixtures = [200, 203, 206, 209].map(|long| {
        fixture_of(CollectionStorageMode::RowStore, |row| {
            let body = if row == long { &words } else { "" };
            format!("{} {body}", format!("{TERM} ").repeat(600))
        })
    });
    let needed = || {
        fixtures.each_ref().map(|midge| {
            [
                smallest_budget(|request| visited(midge, request).is_ok()),
                smallest_budget(|request| candidates(midge, request).is_ok()),
            ]
        })
    };
    let expected = singly(needed);

    // Act
    let batched = needed();

    // Assert
    assert_eq!(batched, expected);
}

#[test]
fn should_stop_reading_ahead_once_the_visitor_holds_most_of_the_memory() {
    // Arrange
    let midge = fixture();
    let after = ROWS - 151;
    let visit = || {
        let request = TestRequest::with_budget(1_000_000);
        let context = request.context();
        let mut kept = None;
        let mut in_use = Vec::new();
        let visited = midge.visit_fulltext_term_with_request::<CassieError>(
            TABLE,
            INDEX,
            TERM,
            &context,
            |_, name, _| {
                if name == id(150) {
                    kept = Some(context.reserve(600_000)?);
                    VALUE_READ_CALLS.set(0);
                } else if kept.is_some() {
                    in_use.push(request.current_query_memory_bytes());
                }
                Ok(())
            },
        );
        visited.expect("visit");
        (in_use, VALUE_READ_CALLS.take())
    };
    let expected = singly(visit);

    // Act
    let batched = visit();

    // Assert
    assert_eq!(expected.1, after);
    assert_eq!(batched, expected);
}

#[test]
fn should_release_the_memory_of_each_value_when_it_is_used() {
    // Arrange
    let midge = fixture();
    let in_use = || {
        let request = TestRequest::default();
        let mut bytes = Vec::new();
        midge
            .visit_fulltext_term_with_request::<CassieError>(
                TABLE,
                INDEX,
                TERM,
                &request.context(),
                |_, _, _| {
                    bytes.push(request.current_query_memory_bytes());
                    Ok(())
                },
            )
            .expect("visit");
        bytes
    };
    let single = singly(in_use);

    // Act
    let batched = in_use();

    // Assert
    let ahead = batched.iter().zip(&single).map(|(all, own)| all - own);
    let ahead = ahead.collect::<Vec<_>>();
    assert!(ahead.iter().any(|bytes| *bytes > 0), "nothing read ahead");
    assert_eq!(ahead.last(), Some(&0));
    let falls = ahead.windows(2).filter(|pair| pair[1] < pair[0]).count();
    assert!(falls > ROWS * 9 / 10, "released {falls} times");
}

#[test]
fn should_read_the_row_markers_of_a_column_table_together() {
    // Arrange
    let midge = fixture_of(CollectionStorageMode::ColumnStore, |row| {
        format!("{TERM} word{row}")
    });
    let request = TestRequest::default();
    let expected = singly(|| candidates(&midge, &request)).expect("single reads");
    let _single = VALUE_READ_CALLS.take();

    // Act
    let found = candidates(&midge, &request).expect("batch reads");
    let calls = VALUE_READ_CALLS.take();

    // Assert
    assert_eq!(found, expected);
    assert_eq!(found.document_stats.len(), ROWS);
    assert!((2..=12).contains(&calls), "{calls} calls for {ROWS} rows");
}

#[test]
fn should_read_each_value_once_when_documents_fill_most_of_the_memory() {
    // Arrange
    let words = (0..1_000).map(|word| format!("word{word}"));
    let words = words.collect::<Vec<_>>().join(" ");
    let midge = fixture_of(CollectionStorageMode::RowStore, |_| {
        format!("{TERM} {words}")
    });
    let request = TestRequest::with_budget(2 * 1024 * 1024);
    let _setup = VALUES_READ.take();

    // Act
    let found = visited(&midge, &request).expect("visit");
    let values = VALUES_READ.take();

    // Assert
    assert_eq!(found.len(), ROWS);
    assert!(
        (2 * ROWS..2 * ROWS + 128).contains(&values),
        "{values} values for {ROWS} rows"
    );
}

#[test]
fn should_read_one_value_at_a_time_after_a_document_needed_the_memory() {
    // Arrange
    let words = (0..1_000).map(|word| format!("word{word}"));
    let words = words.collect::<Vec<_>>().join(" ");
    let midge = fixture_of(CollectionStorageMode::RowStore, |row| {
        let body = if row == 100 { &words } else { "" };
        format!("{TERM} {body}")
    });
    let smallest = singly(|| smallest_budget(|request| visited(&midge, request).is_ok()));
    let calls_after = |budget| {
        let request = TestRequest::with_budget(budget);
        let mut calls = 0;
        let visited = midge.visit_fulltext_term_with_request::<CassieError>(
            TABLE,
            INDEX,
            TERM,
            &request.context(),
            |_, name, _| {
                if name == id(100) {
                    VALUE_READ_CALLS.set(0);
                }
                calls = VALUE_READ_CALLS.get();
                Ok(())
            },
        );
        visited.map(|_| calls).expect("visit")
    };

    // Act
    let calls = [smallest, smallest + 100_000].map(calls_after);

    // Assert
    assert_eq!(calls, [ROWS - 101; 2]);
}
