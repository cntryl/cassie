use std::path::PathBuf;

use cassie_runtime::CassieError;
use cassie_storage::adapter::{set_document_write_storage_failures, DocumentWriteStorageFailure};

use super::{Cassie, DatabaseRestoreSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

const RESTORED: &str = "restored";

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn memory() -> Cassie {
    memory_with_config(CassieRuntimeConfig::default())
}

fn memory_with_config(config: CassieRuntimeConfig) -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("start fixture");
    cassie
}

fn local(directory: &Directory) -> Cassie {
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&directory.0, CassieRuntimeConfig::default())
            .expect("local fixture");
    cassie.startup().expect("start local fixture");
    cassie
}

fn run(cassie: &Cassie, database: &str, statement: &str) -> Vec<Vec<Value>> {
    let session = cassie.create_session("tester", Some(database.to_string()));
    cassie
        .execute_sql(&session, statement, vec![])
        .expect("statement")
        .rows()
        .to_vec()
}

/// An image of `rows` rows that each hold a text of `width` characters.
fn image(cassie: &Cassie, rows: usize, width: usize) -> Vec<u8> {
    run(
        cassie,
        "postgres",
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)",
    );
    run(
        cassie,
        "postgres",
        &format!(
            "INSERT INTO docs SELECT x, repeat('x', {width}) FROM generate_series(1, {rows}) s(x)"
        ),
    );
    let mut backup = cassie.begin_database_backup("postgres").expect("backup");
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("image chunk") {
        image.extend_from_slice(&chunk);
    }
    image
}

fn stage(cassie: &Cassie) -> DatabaseRestoreSession {
    cassie.begin_database_restore(RESTORED).expect("staging")
}

fn restored_rows(cassie: &Cassie, database: &str) -> Vec<Vec<Value>> {
    run(
        cassie,
        database,
        "SELECT COUNT(*), SUM(length(body)) FROM docs",
    )
}

fn is_visible(cassie: &Cassie) -> bool {
    cassie
        .midge
        .get_database(RESTORED)
        .expect("target lookup")
        .is_some()
}

/// The magic bytes, then one piece for each frame of `image`.
fn frames(image: &[u8]) -> Vec<&[u8]> {
    let (magic, mut rest) = image.split_at(super::DATABASE_IMAGE_MAGIC.len());
    let mut frames = vec![magic];
    while let Some(length) = rest.first_chunk::<4>() {
        let length = usize::try_from(u32::from_be_bytes(*length)).expect("frame length");
        let (frame, next) = rest.split_at(4 + length);
        frames.push(frame);
        rest = next;
    }
    frames
}

#[cfg(feature = "replay-benchmark-observation")]
fn commits_of_the_data(rows: usize, width: usize) -> (u64, u64) {
    let cassie = memory();
    let image = image(&cassie, rows, width);
    let mut restore = stage(&cassie);
    let (pushed, observed) =
        cassie_storage::adapter::observe_native_commits(|| restore.push_chunk(&image));
    pushed.expect("complete image");
    (observed.attempted, restore.data_count)
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_restore_a_thousand_keys_in_one_commit() {
    // Arrange
    let rows = 200;

    // Act
    let (commits, keys) = commits_of_the_data(rows, 10);

    // Assert
    assert!(keys >= 1_000, "{keys} keys");
    assert_eq!(commits, 1);
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_bound_a_restore_commit_by_its_size() {
    // Arrange
    let rows = 8;
    let width = 400 * 1024;

    // Act
    let (commits, _) = commits_of_the_data(rows, width);

    // Assert
    assert!((4..=5).contains(&commits), "{commits} commits");
}

#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_commit_an_oversized_entry_as_soon_as_it_arrives() {
    // Arrange
    let cassie = memory();
    let image = image(&cassie, 1, 1_500 * 1024);
    let mut restore = stage(&cassie);
    let frames = frames(&image);
    let oversized = frames
        .iter()
        .position(|frame| frame.len() > 1024 * 1024)
        .expect("oversized frame");
    for frame in &frames[..oversized] {
        restore.push_chunk(frame).expect("frame");
    }

    // Act
    let (pushed, observed) =
        cassie_storage::adapter::observe_native_commits(|| restore.push_chunk(frames[oversized]));

    // Assert
    pushed.expect("oversized entry");
    assert!(observed.attempted >= 1, "the entry waits in memory");
}

#[test]
fn should_leave_little_of_a_restore_in_the_shared_write_memory() {
    // Arrange
    let mebibyte = 1024 * 1024;
    let directory = Directory(std::env::temp_dir().join(format!(
        "cassie-restore-write-memory-{}",
        uuid::Uuid::new_v4()
    )));
    let source = memory();
    let image = image(&source, 24, mebibyte);
    let cassie = local(&directory);
    let mut restore = stage(&cassie);

    // Act
    restore.push_chunk(&image).expect("complete image");
    let unflushed = cassie
        .midge
        .native_memory_diagnostics()
        .expect("storage memory")
        .runtime
        .total_memtable_bytes;

    // Assert
    assert!(unflushed < 10 * mebibyte, "{unflushed} bytes are unflushed");
    restore.finish().expect("publish");
}

#[test]
fn should_wait_for_storage_that_refuses_a_restore_commit() {
    // Arrange
    let cassie = memory();
    let image = image(&cassie, 300, 40);
    let mut restore = stage(&cassie);

    // Act
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 3);
    let pushed = restore.push_chunk(&image);

    // Assert
    pushed.expect("the stall clears");
    restore.finish().expect("publish");
    assert_eq!(
        restored_rows(&cassie, RESTORED),
        vec![vec![Value::Int64(300), Value::Int64(12_000)]]
    );
}

#[test]
fn should_stop_a_memory_restore_after_persistent_write_stalls() {
    // Arrange
    let cassie = memory();
    let image = image(&cassie, 1, 40);
    let mut restore = stage(&cassie);
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 4);

    // Act
    let result = restore.push_chunk(&image).and_then(|()| restore.finish());

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(message))
        if message.contains("memory storage is full")));
    assert!(!is_visible(&cassie));
}

#[test]
fn should_restore_more_keys_than_one_transaction_can_hold() {
    // Arrange
    let source = memory();
    let image = image(&source, 1_500, 10);
    let small = memory_with_config(CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(12 * 1024 * 1024),
        ..CassieRuntimeConfig::default()
    });
    let mut restore = stage(&small);

    // Act
    let pushed = restore.push_chunk(&image);

    // Assert
    pushed.expect("smaller commits fit");
    restore.finish().expect("publish");
    assert_eq!(
        restored_rows(&small, RESTORED),
        vec![vec![Value::Int64(1_500), Value::Int64(15_000)]]
    );
}

#[test]
fn should_restore_the_same_rows_for_each_chunk_size() {
    // Arrange
    let cassie = memory();
    let image = image(&cassie, 300, 40);

    for size in [1, 7, 4_096, image.len()] {
        // Act
        let target = format!("restored_{size}");
        let mut restore = cassie.begin_database_restore(&target).expect("staging");
        for chunk in image.chunks(size) {
            restore.push_chunk(chunk).expect("chunk");
        }
        restore.finish().expect("publish");

        // Assert
        assert_eq!(
            restored_rows(&cassie, &target),
            vec![vec![Value::Int64(300), Value::Int64(12_000)]],
            "chunks of {size} bytes"
        );
    }
}

#[test]
fn should_reject_bytes_after_the_footer_of_the_same_chunk() {
    // Arrange
    let cassie = memory();
    let mut image = image(&cassie, 3, 10);
    image.push(0);
    let mut restore = stage(&cassie);

    // Act
    let pushed = restore.push_chunk(&image);
    let finished = restore.finish();

    // Assert
    assert!(pushed
        .expect_err("trailing byte")
        .to_string()
        .contains("after footer"));
    assert!(finished.is_err());
    assert!(!is_visible(&cassie));
}

#[test]
fn should_never_publish_a_restore_after_a_failed_write() {
    // Arrange
    let cassie = memory();
    let image = image(&cassie, 6, 400 * 1024);
    let mut restore = stage(&cassie);

    // Act: a client that sends each frame, whatever the answers are.
    set_document_write_storage_failures(DocumentWriteStorageFailure::Fenced, 1);
    let errors = frames(&image)
        .into_iter()
        .filter_map(|frame| restore.push_chunk(frame).err())
        .collect::<Vec<_>>();
    let finished = restore.finish();
    restore.abort().expect("remove staging");

    // Assert
    assert!(errors[0].to_string().contains("fenced"), "{}", errors[0]);
    assert!(errors.len() > 1, "a failed restore accepts no more data");
    assert!(finished.is_err());
    assert!(!is_visible(&cassie));
    let mut second = stage(&cassie);
    second.push_chunk(&image).expect("complete image");
    second.finish().expect("publish the second attempt");
    assert_eq!(
        restored_rows(&cassie, RESTORED),
        vec![vec![Value::Int64(6), Value::Int64(6 * 400 * 1024)]]
    );
}

#[test]
fn should_remove_the_committed_part_of_an_interrupted_restore_at_startup() {
    // Arrange
    let directory = Directory(std::env::temp_dir().join(format!(
        "cassie-interrupted-restore-{}",
        uuid::Uuid::new_v4()
    )));
    let cassie = local(&directory);
    let image = image(&cassie, 8, 400 * 1024);
    let mut restore = stage(&cassie);
    restore
        .push_chunk(&image[..image.len() - 200])
        .expect("incomplete image");

    // Act: without its staging record, the session leaves the family as a crash would.
    let staged = restore.staged.take().expect("staged family");
    drop(restore);
    drop(cassie);
    let reopened = local(&directory);

    // Assert
    assert!(!is_visible(&reopened));
    let families = reopened
        .midge
        .physical_family_names_for_test()
        .expect("families");
    assert!(!families.contains(&staged.metadata.physical_family));
    let mut second = stage(&reopened);
    second.push_chunk(&image).expect("complete image");
    second.finish().expect("publish");
    assert_eq!(
        restored_rows(&reopened, RESTORED),
        vec![vec![Value::Int64(8), Value::Int64(8 * 400 * 1024)]]
    );
}
