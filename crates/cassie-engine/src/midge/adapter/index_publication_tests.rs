//! SQL index publication around an independently prepared journal.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::catalog::{IndexKind, IndexMeta};
use cassie_storage::adapter::Midge;

#[test]
fn should_publish_target_index_when_unrelated_journal_appears_after_the_check() {
    // Arrange
    let cassie = crate::app::Cassie::new_in_memory_with_config(
        crate::config::CassieRuntimeConfig::default(),
    )
    .expect("Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, "CREATE TABLE target_rows (id INT)", vec![])
        .expect("target");
    cassie
        .execute_sql(&session, "CREATE TABLE other_rows (id INT)", vec![])
        .expect("other");
    let other = IndexMeta {
        definition_semantics_version: 0,
        collection: "other_rows".to_owned(),
        name: "other_idx".to_owned(),
        field: "id".to_owned(),
        fields: vec!["id".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    };
    let midge = Arc::clone(&cassie.midge);
    Midge::observe_next_index_journal_check_for_test(move || {
        std::thread::spawn(move || {
            cassie_storage::adapter::set_index_publication_failure_point(true);
            let result = midge.put_index(&other);
            cassie_storage::adapter::set_index_publication_failure_point(false);
            assert!(result.is_err(), "leave an unrelated prepared journal");
        })
        .join()
        .expect("journal worker");
    });

    // Act
    let target = cassie.execute_sql(
        &session,
        "CREATE INDEX target_idx ON target_rows (id)",
        vec![],
    );

    // Assert
    target.expect("target publication remains successful");
    assert!(cassie
        .catalog
        .get_index("target_rows", "target_idx")
        .is_some());
    assert!(cassie
        .midge
        .get_index("target_rows", "target_idx")
        .expect("durable target")
        .is_some());
    assert!(cassie
        .midge
        .has_prepared_index_publication_for_test("other_rows", "other_idx")
        .expect("journal remains"));
    cassie
        .midge
        .replay_pending_index_publications()
        .expect("explicit recovery");
    assert!(!cassie
        .midge
        .has_prepared_index_publication_for_test("other_rows", "other_idx")
        .expect("journal removed"));
}

#[test]
fn should_keep_the_original_table_until_its_prepared_index_has_recovered() {
    // Arrange
    let cassie = crate::app::Cassie::new_in_memory_with_config(
        crate::config::CassieRuntimeConfig::default(),
    )
    .expect("in-memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let sql = |statement| cassie.execute_sql(&session, statement, vec![]);
    let table = "recovery_target";
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: table.into(),
        name: "recovery_target_tag_idx".into(),
        field: "tag".into(),
        fields: vec!["tag".into()],
        expressions: vec![],
        include_fields: vec![],
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    };
    let relation_id = || {
        cassie
            .midge
            .collection_metadata(table)
            .expect("read durable table metadata")
            .expect("table descriptor")
            .storage_id
    };
    sql("CREATE TABLE recovery_target (tag TEXT)").expect("create original");
    sql("INSERT INTO recovery_target VALUES ('original')").expect("seed original");
    let original_id = relation_id();
    assert_ne!(original_id, 0);
    cassie_storage::adapter::set_index_publication_failure_point(true);
    let prepared = cassie.midge.put_index(&index);
    cassie_storage::adapter::set_index_publication_failure_point(false);
    assert!(prepared.is_err(), "force a prepared scalar publication");
    assert!(cassie
        .midge
        .has_prepared_index_publication_for_test(table, &index.name)
        .expect("read journal"));

    // Act
    let blocked = sql("DROP TABLE recovery_target");

    // Assert
    assert!(
        blocked.is_err(),
        "DROP TABLE succeeded with a prepared publication"
    );
    assert_eq!(relation_id(), original_id);
    assert_eq!(
        sql("SELECT tag FROM recovery_target")
            .expect("original remains readable")
            .rows(),
        &[vec![crate::types::Value::String("original".into())]]
    );
    cassie
        .midge
        .replay_pending_index_publications()
        .expect("recover original index");
    assert_eq!(
        cassie
            .midge
            .get_index(table, &index.name)
            .expect("read recovered index")
            .expect("index on original")
            .relation_id(),
        Some(original_id)
    );
    sql("DROP TABLE recovery_target").expect("drop after recovery");
    sql("CREATE TABLE recovery_target (tag TEXT)").expect("create replacement");
    cassie
        .midge
        .replay_pending_index_publications()
        .expect("replay after replacement");
    let replacement_id = relation_id();
    assert_ne!(replacement_id, 0);
    assert_ne!(replacement_id, original_id);
    assert!(cassie
        .midge
        .get_index(table, &index.name)
        .expect("replacement indexes")
        .is_none());
    assert_eq!(
        sql("SELECT tag FROM recovery_target")
            .expect("replacement is readable")
            .rows(),
        &[] as &[Vec<crate::types::Value>]
    );
}

#[test]
fn should_recheck_pending_publications_before_committing_a_staged_table_drop() {
    // Arrange
    let cassie = crate::app::Cassie::new_in_memory_with_config(
        crate::config::CassieRuntimeConfig::default(),
    )
    .expect("in-memory Cassie");
    cassie.startup().expect("startup");
    let dropping = cassie.create_session("dropping", None);
    let reader = cassie.create_session("reader", None);
    let table = "staged_drop_target";
    cassie
        .execute_sql(
            &dropping,
            "CREATE TABLE staged_drop_target (tag TEXT)",
            vec![],
        )
        .expect("original table");
    cassie
        .execute_sql(
            &dropping,
            "INSERT INTO staged_drop_target VALUES ('original')",
            vec![],
        )
        .expect("original row");
    cassie
        .execute_sql(&dropping, "BEGIN", vec![])
        .expect("begin drop");
    cassie
        .execute_sql(&dropping, "DROP TABLE staged_drop_target", vec![])
        .expect("private table drop");
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: table.into(),
        name: "staged_drop_tag_idx".into(),
        field: "tag".into(),
        fields: vec!["tag".into()],
        expressions: vec![],
        include_fields: vec![],
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: BTreeMap::new(),
    };
    cassie_storage::adapter::set_index_publication_failure_point(true);
    let prepared = cassie.midge.put_index(&index);
    cassie_storage::adapter::set_index_publication_failure_point(false);
    assert!(prepared.is_err());
    assert!(cassie
        .midge
        .has_prepared_index_publication_for_test(table, &index.name)
        .expect("new durable journal"));

    // Act
    let commit = cassie.execute_sql(&dropping, "COMMIT", vec![]);

    // Assert
    assert!(
        commit.is_err(),
        "staged drop must recheck journals before publication"
    );
    assert_eq!(
        cassie
            .execute_sql(&reader, "SELECT tag FROM staged_drop_target", vec![])
            .expect("original table remains")
            .rows(),
        &[vec![crate::types::Value::String("original".into())]]
    );
    assert!(cassie
        .midge
        .has_prepared_index_publication_for_test(table, &index.name)
        .expect("journal preserved"));
}
