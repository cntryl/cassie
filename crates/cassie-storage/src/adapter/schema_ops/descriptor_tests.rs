use std::sync::Arc;

use crate::adapter::{FieldSchema, Midge, Schema, StorageOverlay};

fn field(name: &str) -> FieldSchema {
    FieldSchema {
        name: name.to_owned(),
        data_type: cassie_core::types::DataType::Int,
        nullable: true,
    }
}

/// Creates a table with one column and returns its storage identity.
fn create(midge: &Midge, table: &str) -> u64 {
    midge
        .create_collection(
            table,
            Schema {
                fields: vec![field("id")],
            },
        )
        .expect("create table");
    midge.row_schema(table).expect("row schema").relation_id
}

#[test]
fn should_read_no_schema_version_of_another_table_under_the_name() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let live = create(&midge, "live");
    let stage = create(&midge, "stage");
    midge
        .alter_collection_add_column("stage", field("extra"))
        .expect("add a column");
    midge
        .rename_collection("live", "retired")
        .expect("retire the table");
    midge
        .rename_collection("stage", "live")
        .expect("replace the table");

    // Act
    let versions = [("live", live), ("live", stage), ("retired", live)].map(|(name, id)| {
        midge
            .relation_schema_version(name, id)
            .expect("read the version")
    });

    // Assert
    assert_eq!(versions, [None, Some(2), Some(1)]);
}

#[test]
fn should_read_the_schema_version_that_a_schema_transaction_staged() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let live = create(&midge, "live");
    let overlay = Arc::new(parking_lot::Mutex::new(StorageOverlay::default()));
    let scope = midge
        .enter_transactional_ddl_scope("postgres", overlay, true)
        .expect("enter the schema transaction");
    midge
        .rename_collection("live", "renamed")
        .expect("rename the table");
    midge
        .alter_collection_add_column("renamed", field("extra"))
        .expect("add a column");

    // Act
    let staged = midge.relation_schema_version("renamed", live);
    drop(scope);
    let committed = midge.relation_schema_version("live", live);

    // Assert
    assert_eq!(staged.expect("staged version"), Some(2));
    assert_eq!(committed.expect("committed version"), Some(1));
}
