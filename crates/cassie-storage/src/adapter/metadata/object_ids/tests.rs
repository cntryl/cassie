use super::Midge;
use crate::adapter::key_encoding;
use cassie_core::types::object_id::FIRST_NORMAL_OBJECT_ID;

#[test]
fn should_reserve_a_batch_across_the_legacy_vector_oid_range() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory store");
    let mut tx = midge.begin_schema_rw_tx().expect("counter transaction");
    let start = 99_999 - u64::from(FIRST_NORMAL_OBJECT_ID);
    tx.put(
        key_encoding::object_id_counter_key(),
        serde_json::to_vec(&start).expect("encode starting counter"),
        None,
    )
    .expect("set counter before reserved range");
    tx.commit(midge.write_options_buffered())
        .expect("publish starting counter");

    // Act
    let batch = midge
        .allocate_object_ids::<3>()
        .expect("allocate next three object IDs");
    let next = midge
        .allocate_object_id()
        .expect("allocate another object ID");

    // Assert
    let oids = batch.map(|id| id + u64::from(FIRST_NORMAL_OBJECT_ID));
    assert_eq!(oids, [100_000, 132_768, 132_769]);
    assert_eq!(next + u64::from(FIRST_NORMAL_OBJECT_ID), 132_770);
}
