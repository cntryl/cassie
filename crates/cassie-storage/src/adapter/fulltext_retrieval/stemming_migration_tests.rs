use std::collections::BTreeMap;

use super::{codec, CassieError, IndexMeta, Midge};
use crate::adapter::StorageFamily;
use cassie_core::catalog::declarations::IndexKind;
use cassie_core::types::{DataType, FieldSchema, Schema};

fn put_index(midge: &Midge, collection: &str, name: &str, options: BTreeMap<String, String>) {
    midge
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: collection.into(),
            name: name.into(),
            field: "body".into(),
            fields: vec!["body".into()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::FullText,
            unique: false,
            options,
        })
        .expect("register persisted index definition");
    let index = midge
        .get_index(collection, name)
        .expect("read index")
        .expect("stored index");
    midge
        .rebuild_fulltext_index_for_index(&index)
        .expect("build postings");
}

/// Refs #2703.
#[test]
fn should_rebuild_only_english_postings_on_open() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory Midge");
    let collection = "stemmer_upgrade";
    midge
        .create_collection(
            collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".into(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            },
        )
        .expect("create full-text source");
    midge
        .put_document(
            collection,
            Some("doc-1".into()),
            serde_json::json!({"body":"geologist"}),
        )
        .expect("write source text");
    for (name, options) in [
        (
            "stemmed",
            BTreeMap::from([
                ("stemming".into(), "english".into()),
                ("synonyms".into(), "geologist,geology".into()),
            ]),
        ),
        ("plain", BTreeMap::new()),
    ] {
        put_index(&midge, collection, name, options);
    }
    let index = midge
        .get_index(collection, "stemmed")
        .expect("read index")
        .expect("stored index");
    let (relation_id, index_id) = Midge::fulltext_storage_ids(&index).expect("storage IDs");
    let key = Midge::fulltext_index_key(relation_id, index_id);
    let raw = midge
        .raw_get(StorageFamily::Data, &key)
        .expect("read header")
        .expect("saved header");
    let mut header = codec::decode_metadata(&raw).expect("decode header");
    header.version = 5;
    midge
        .raw_put(StorageFamily::Data, &key, &codec::encode_metadata(&header))
        .expect("restore old state marker");
    let rebuilds = || {
        midge.fulltext_maintenance_metrics()["fulltext_rebuilds_total"]
            .as_u64()
            .expect("rebuild tally")
    };
    let before = rebuilds();

    // Act
    let old_terms = midge.fulltext_index_terms(collection, "stemmed", "geo", 10);
    midge
        .reconcile_fulltext_indexes()
        .expect("rebuild English postings");
    let plain_terms = midge
        .fulltext_index_terms(collection, "plain", "geo", 10)
        .expect("plain terms");
    let rebuilt_terms = midge
        .fulltext_index_terms(collection, "stemmed", "geo", 10)
        .expect("rebuilt terms");
    let after_reconcile = rebuilds();
    midge
        .alter_fulltext_index_analyzer::<CassieError>(
            collection,
            "stemmed",
            |options| {
                options.insert("boost".into(), "2".into());
                Ok(())
            },
            |_| {},
        )
        .expect("alter scoring with the old synonym declaration");
    let altered_terms = midge
        .fulltext_index_terms(collection, "stemmed", "geo", 10)
        .expect("terms after altering scoring");

    // Assert
    assert!(old_terms.is_err());
    assert_eq!(after_reconcile - before, 1);
    assert_eq!(plain_terms, [("geologist".to_owned(), 1)]);
    assert_eq!(rebuilt_terms, [("geolog".to_owned(), 1)]);
    assert_eq!(altered_terms, rebuilt_terms);
}
