//! A `CREATE INDEX` that ends early leaves nothing behind: the next one is not
//! refused with 55P03, and the same name can be used again (#2200).

use std::collections::BTreeSet;
use std::sync::Arc;

use cassie::app::Cassie;
use cassie::embeddings::{Embedding, EmbeddingError, EmbeddingProvider};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_storage::adapter::{Midge, StorageFamily};
use cassie_storage::StorageError;

use crate::support_sql as support;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 3] = [
    "CREATE TABLE b (id INT PRIMARY KEY, v INT, body TEXT, seen_at TIMESTAMP, \
     near VECTOR(3), far VECTOR(3))",
    "INSERT INTO b VALUES (1, 1, 'alpha', '2026-01-01T00:00:00', '[1,0,0]', '[0,1,0]')",
    "CREATE TABLE o (v INT)",
];

/// One build of every index method that stores data.
const BUILDS: [&str; 7] = [
    "CREATE INDEX b_scalar ON b (v)",
    "CREATE UNIQUE INDEX b_unique ON b (v)",
    "CREATE INDEX b_column ON b USING column (v)",
    "CREATE INDEX b_text ON b USING fulltext (body)",
    "CREATE INDEX b_time ON b USING time_series (seen_at) WITH (bucket_width = '1 hour')",
    "CREATE INDEX b_near ON b USING hnsw (near vector_l2_ops)",
    "CREATE INDEX b_far ON b USING ivfflat (far vector_l2_ops)",
];

/// Gives every text the same vector.
#[derive(Debug)]
struct OneVector;

impl EmbeddingProvider for OneVector {
    fn provider_name(&self) -> &'static str {
        "local"
    }

    fn model_name(&self) -> &'static str {
        "one-vector"
    }

    fn dimensions(&self) -> usize {
        3
    }

    fn embed_documents(&self, inputs: &[String]) -> Result<Vec<Embedding>, EmbeddingError> {
        let vector = Embedding {
            values: vec![1.0, 0.0, 0.0],
        };
        Ok(vec![vector; inputs.len()])
    }
}

/// `"ok"`, or the SQLSTATE that `sql` fails with.
fn outcome(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

/// What a failed build, a build on another table and the same build again
/// return.
fn after_a_failure(fixture: &SqlFixture, build: &str, failed: String) -> [String; 4] {
    [
        failed,
        outcome(fixture, "CREATE INDEX o_v ON o (v)"),
        outcome(fixture, "DROP INDEX o_v"),
        outcome(fixture, build),
    ]
}

/// Fails every build of `BUILDS` with `failure` after it stored its data.
fn builds_that_fail(label: &str, failure: fn() -> StorageError) -> Vec<[String; 4]> {
    let fixture = sql_fixture(label, &SETUP);
    BUILDS
        .iter()
        .map(|build| {
            Midge::observe_next_index_build_for_test(move || Err(failure()));
            let failed = outcome(&fixture, build);
            after_a_failure(&fixture, build, failed)
        })
        .collect()
}

fn recovered(state: &str) -> Vec<[String; 4]> {
    let row = [state, "ok", "ok", "ok"].map(str::to_owned);
    vec![row; BUILDS.len()]
}

fn data_keys(cassie: &Cassie) -> BTreeSet<Vec<u8>> {
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &[])
        .expect("scan the data")
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

#[test]
fn should_build_again_after_a_canceled_build_of_every_method() {
    // Arrange
    let fixture = sql_fixture("canceled-index-build", &SETUP);

    // Act
    let results: Vec<_> = BUILDS
        .iter()
        .map(|build| {
            let cancellation = QueryCancellationHandle::new();
            let canceled = cancellation.clone();
            Midge::observe_next_index_build_for_test(move || {
                canceled.cancel();
                Ok(())
            });
            let failed = fixture
                .cassie
                .execute_sql_with_cancellation(&fixture.session, build, vec![], &cancellation)
                .map_or_else(|error| error.sql_state().to_owned(), |_| "ok".to_owned());
            after_a_failure(&fixture, build, failed)
        })
        .collect();

    // Assert
    assert_eq!(results, recovered("57014"));
}

#[test]
fn should_build_again_after_a_timed_out_build_of_every_method() {
    // Arrange
    let failure = || StorageError::DeadlineExceeded;

    // Act
    let results = builds_that_fail("timed-out-index-build", failure);

    // Assert
    assert_eq!(results, recovered("57014"));
}

#[test]
fn should_build_again_after_a_build_of_every_method_is_refused_memory() {
    // Arrange
    let failure = || StorageError::ResourceLimit("query memory budget".to_owned());

    // Act
    let results = builds_that_fail("refused-index-build", failure);

    // Assert
    assert_eq!(results, recovered("54000"));
}

#[test]
fn should_build_again_after_a_build_of_every_method_fails_on_a_row() {
    // Arrange
    let failure = || StorageError::UnsupportedIndexValue("a value without a key".to_owned());

    // Act
    let results = builds_that_fail("unkeyed-index-build", failure);

    // Assert
    assert_eq!(results, recovered("0A000"));
}

#[test]
fn should_remove_what_a_failed_build_of_every_method_stored() {
    // Arrange
    let fixture = sql_fixture("failed-index-build-data", &SETUP);

    // Act
    let left: Vec<usize> = BUILDS
        .iter()
        .map(|build| {
            let before = data_keys(&fixture.cassie);
            Midge::observe_next_index_build_for_test(|| Err(StorageError::QueryCanceled));
            let _ = outcome(&fixture, build);
            data_keys(&fixture.cassie).difference(&before).count()
        })
        .collect();

    // Assert
    assert_eq!(left, vec![0; BUILDS.len()]);
}

#[test]
fn should_find_nothing_to_repair_when_it_starts_after_failed_builds() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("failed-index-build-restart");
    let open = || {
        let cassie = Cassie::new_with_data_dir(&path).expect("open Cassie");
        cassie.startup().expect("start Cassie");
        cassie
    };
    let indexes = |cassie: &Cassie| {
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "SELECT indexname FROM pg_catalog.pg_indexes WHERE tablename = 'b'",
                vec![],
            )
            .expect("list the indexes")
            .rows()
            .len()
    };
    let cassie = open();
    support::install_vector_extension(&cassie);
    let session = cassie.create_session("tester", None);
    for sql in SETUP {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let before = indexes(&cassie);
    for build in BUILDS {
        Midge::observe_next_index_build_for_test(|| Err(StorageError::QueryCanceled));
        assert!(
            cassie.execute_sql(&session, build, vec![]).is_err(),
            "{build}"
        );
    }
    drop(session);
    drop(cassie);

    // Act
    let cassie = open();
    let published = indexes(&cassie);
    let session = cassie.create_session("tester", None);
    let rebuilt: Vec<bool> = BUILDS
        .iter()
        .map(|build| cassie.execute_sql(&session, build, vec![]).is_ok())
        .collect();

    // Assert
    assert_eq!(published, before);
    assert_eq!(rebuilt, vec![true; BUILDS.len()]);
}

#[test]
fn should_leave_no_index_when_a_transaction_with_a_build_is_rolled_back() {
    // Arrange
    let fixture = sql_fixture("rolled-back-index-build", &SETUP);
    let build = BUILDS[0];

    // Act
    let results = [
        "BEGIN",
        build,
        "ROLLBACK",
        build,
        "DROP INDEX b_scalar",
        "BEGIN",
    ]
    .map(|sql| outcome(&fixture, sql));
    Midge::observe_next_index_build_for_test(|| Err(StorageError::QueryCanceled));
    let failed = [build, "ROLLBACK", build].map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(results, ["ok"; 6]);
    assert_eq!(failed, ["57014", "ok", "ok"]);
}

#[test]
fn should_finish_a_vector_index_once_its_rows_hold_their_embeddings() {
    // Arrange
    let mut fixture = sql_fixture(
        "canceled-embedding-index",
        &[
            "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, embedding VECTOR(3))",
            "INSERT INTO docs (id, body) VALUES (1, 'alpha')",
            "CREATE TABLE o (v INT)",
        ],
    );
    fixture.cassie.embedding_provider = Arc::new(OneVector);
    let cancellation = QueryCancellationHandle::new();
    let canceled = cancellation.clone();
    // The rows are written by now.
    Midge::observe_next_index_build_for_test(move || {
        canceled.cancel();
        Ok(())
    });

    // Act
    let build = fixture.cassie.execute_sql_with_cancellation(
        &fixture.session,
        "CREATE INDEX docs_v ON docs USING vector (embedding) WITH (source_field = body)",
        vec![],
        &cancellation,
    );
    let next = outcome(&fixture, "CREATE INDEX o_v ON o (v)");
    let embedded = fixture
        .rows("SELECT id FROM docs WHERE embedding IS NOT NULL")
        .len();
    // The PostgreSQL catalogs list no index of this Cassie method.
    let index = [
        outcome(&fixture, "CREATE INDEX docs_v ON o (v)"),
        outcome(&fixture, "DROP INDEX docs_v"),
    ];

    // Assert
    assert_eq!(next, "ok");
    assert_eq!(embedded, 1, "{:?}", build.err());
    assert_eq!(index, ["42P07", "ok"], "{:?}", build.err());
}

#[test]
fn should_keep_the_primary_key_of_a_table_whose_creation_is_canceled() {
    // Arrange
    let fixture = sql_fixture("canceled-table-index", &["CREATE TABLE o (v INT)"]);
    let cancellation = QueryCancellationHandle::new();
    let canceled = cancellation.clone();
    Midge::observe_next_index_build_for_test(move || {
        canceled.cancel();
        Ok(())
    });

    // Act
    let _ = fixture.cassie.execute_sql_with_cancellation(
        &fixture.session,
        "CREATE TABLE t (id INT PRIMARY KEY)",
        vec![],
        &cancellation,
    );
    let results = [
        "CREATE INDEX o_v ON o (v)",
        "INSERT INTO t VALUES (1)",
        "INSERT INTO t VALUES (1)",
    ]
    .map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(results, ["ok", "ok", "23505"]);
}
