//! `COPY` with a row id that no scan could find again.

use crate::support_sql_script::{sql, Database};

/// Two rows `(_id, v)` in the binary format: `("a", 1)` and `("", 5)`.
fn binary_rows() -> Vec<u8> {
    let mut input = b"PGCOPY\n\xff\r\n\0".to_vec();
    input.extend_from_slice(&[0; 8]);
    for (id, value) in [("a", 1_i32), ("", 5)] {
        let length = i32::try_from(id.len()).expect("short id");
        input.extend_from_slice(&2_i16.to_be_bytes());
        input.extend_from_slice(&length.to_be_bytes());
        input.extend_from_slice(id.as_bytes());
        input.extend_from_slice(&4_i32.to_be_bytes());
        input.extend_from_slice(&value.to_be_bytes());
    }
    input.extend_from_slice(&(-1_i16).to_be_bytes());
    input
}

/// Refs #2874.
#[test]
fn should_refuse_an_empty_row_id_in_copy() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (v INT)", "CREATE INDEX i ON t (v)"]);
    let script = [
        sql("COPY t (_id, v) FROM STDIN")
            .copy_input("a\t1\n\t5\n")
            .fails("42601"),
        sql("COPY t (_id, v) FROM STDIN WITH (FORMAT csv)")
            .copy_input("a,1\n\"\",5\n")
            .fails("42601"),
        sql("COPY t (_id, v) FROM STDIN WITH (FORMAT binary)")
            .copy_input(binary_rows())
            .fails("42601"),
        sql("SELECT count(*) FROM t").returns(&["0"]),
        sql("SELECT v FROM t WHERE v IN (1, 5)").returns_nothing(),
        sql("COPY t (_id, v) FROM STDIN")
            .copy_input("a\t1\nb\t5\n")
            .completes("COPY 2"),
        sql("SELECT count(*) FROM t").returns(&["2"]),
        sql("SELECT _id, v FROM t WHERE v = 5").returns(&["b|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
