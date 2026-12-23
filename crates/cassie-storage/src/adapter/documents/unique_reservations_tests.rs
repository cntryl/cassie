//! What a batch does to the unique reservations of the rows it writes.
use super::super::{DocumentWriteBatchOptions, DocumentWriteOp};
use super::{key_encoding, Midge};
use crate::catalog::FieldConstraint;
use cassie_core::types::{DataType, FieldSchema, Schema};

const TABLE: &str = "postgres.public.people";

fn put(id: &str, email: &str) -> DocumentWriteOp {
    DocumentWriteOp::Put {
        id: id.to_owned(),
        payload: serde_json::json!({ "email": email }),
    }
}

/// Who holds each email once a batch over the stored rows `one: a`, `two: b`
/// has released what it must.
fn holders_after_release(batch: &[DocumentWriteOp]) -> [Option<String>; 2] {
    let midge = Midge::new_in_memory("postgres").expect("memory store");
    midge.ensure_families_ready().expect("families");
    midge.create_namespace("postgres.public").expect("schema");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "email".to_owned(),
            data_type: DataType::Text,
            nullable: true,
        }],
    };
    midge.create_collection(TABLE, schema).expect("table");
    let mut constraint = FieldConstraint::<()>::new("email");
    constraint.unique = true;
    midge
        .save_constraints(TABLE, &[constraint])
        .expect("unique constraint");
    for (id, email) in [("one", "a"), ("two", "b")] {
        midge
            .put_document(
                TABLE,
                Some(id.to_owned()),
                serde_json::json!({ "email": email }),
            )
            .expect("row");
    }
    let options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    let context = midge
        .document_write_batch_context::<()>(TABLE, &options)
        .expect("write context");
    let prepared = Midge::prepare_document_writes(TABLE, &[batch], &context, &midge.value_hooks())
        .expect("prepared batch");
    let mut tx = midge.begin_data_rw_tx_for(TABLE).expect("transaction");
    Midge::release_unique_reservations_for_batch(&mut tx, TABLE, &context, &prepared.rows)
        .expect("release");
    ["a", "b"].map(|email| {
        let payload = serde_json::json!({ "email": email });
        let value = crate::adapter::unique_keys::constraint_key_value(
            &context.unique_constraints[0],
            &context.row_schema,
            &payload,
        )
        .expect("key value");
        let key = key_encoding::unique_constraint_reservation_key(TABLE, "email", &value)
            .expect("reservation key");
        tx.get(&key)
            .expect("reservation")
            .map(|owner| String::from_utf8(owner.to_vec()).expect("row id"))
    })
}

#[test]
fn should_keep_the_reservations_of_rows_whose_unique_values_stay() {
    // Arrange
    let batch = [put("one", "a"), put("two", "b")];

    // Act
    let holders = holders_after_release(&batch);

    // Assert
    assert_eq!(holders, [Some("one".to_owned()), Some("two".to_owned())]);
}

#[test]
fn should_release_the_values_that_rows_of_a_batch_trade_or_give_up() {
    // Arrange
    let traded = [put("one", "b"), put("two", "a")];
    let given_up = [
        put("one", "a"),
        DocumentWriteOp::Delete {
            id: "two".to_owned(),
        },
    ];

    // Act
    let holders = [
        holders_after_release(&traded),
        holders_after_release(&given_up),
    ];

    // Assert
    assert_eq!(holders, [[None, None], [Some("one".to_owned()), None]]);
}
