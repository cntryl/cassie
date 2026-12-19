use super::result_pg_error;
use crate::types::Value;
use cassie_runtime::CassieError;
use std::io;

#[test]
fn should_map_simple_result_write_errors_without_claiming_transport_errors() {
    // Arrange
    let memory_error = io::Error::other(CassieError::ResourceLimit(
        "query memory budget exceeded".to_owned(),
    ));
    let oversized_frame = io::Error::new(
        io::ErrorKind::InvalidData,
        "pgwire backend frame exceeds 16777216 bytes",
    );
    let row_shape = super::super::writers::ensure_row_widths(&[vec![Value::Int64(1)]], &[])
        .expect_err("row width mismatch");
    let transport_error = io::Error::other("connection reset");

    // Act
    let memory_result = result_pg_error(&memory_error);
    let frame_result = result_pg_error(&oversized_frame);
    let row_shape_result = result_pg_error(&row_shape);
    let transport_result = result_pg_error(&transport_error);

    // Assert
    assert!(matches!(memory_result, Some(error) if error.code == "54000"));
    assert!(matches!(frame_result, Some(error) if error.code == "54000"));
    assert!(matches!(row_shape_result, Some(error) if error.code == "XX000"));
    assert!(transport_result.is_none());
}
