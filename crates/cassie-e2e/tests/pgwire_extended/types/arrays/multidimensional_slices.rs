//! Multidimensional array slices retain PostgreSQL bounds and wire identity (#807).

use super::super::support_pgwire as wire;
use super::super::support_type_metadata_contract as fixture;

#[test]
fn should_preserve_nondefault_bounds_in_int4_array_text_bind() {
    // Arrange
    let cycle = fixture::execute_cycle(
        "SELECT $1::INT4[] AS items",
        Some((1_007, 0, Some(b"[0:2]={10,20,30}"))),
        0,
        true,
    );

    // Act
    let batches = fixture::run_cycles("issue-807-array-lower-bound-text-bind", &[], vec![cycle]);

    // Assert
    let frames = &batches[0];
    fixture::assert_success(frames);
    let description = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("non-default-bound int4[] RowDescription");
    assert_eq!(
        wire::parse_row_description(&description.1)
            .iter()
            .map(|column| (column.type_oid, column.type_size, column.type_mod))
            .collect::<Vec<_>>(),
        vec![(1_007, -1, -1)]
    );
    assert_eq!(
        wire::data_rows(frames),
        vec![vec![Some("[0:2]={10,20,30}".to_owned())]]
    );
}

#[test]
fn should_distinguish_empty_slices_from_null_arrays_and_bounds() {
    // Arrange
    let cycle = fixture::execute_cycle(
        "SELECT (ARRAY[]::int[])[1:2]::text, (ARRAY[7])[2:3]::text, \
                (NULL::int[])[1:2]::text, (ARRAY[7])[NULL:1]::text, \
                (ARRAY[]::int[])[1:NULL]::text, (ARRAY[7])[:]::text",
        None,
        0,
        true,
    );

    // Act
    let batches = fixture::run_cycles("array-slice-empty-and-null", &[], vec![cycle]);

    // Assert
    fixture::assert_success(&batches[0]);
    assert_eq!(
        wire::data_rows(&batches[0]),
        vec![vec![
            Some("{}".into()),
            Some("{}".into()),
            None,
            None,
            None,
            Some("{7}".into()),
        ]]
    );
}

#[test]
fn should_rebase_all_slice_dimensions_and_keep_element_subscripts() {
    // Arrange
    let cycle = fixture::execute_cycle(
        "SELECT ('[0:2]={4,5,6}'::int[])[0:1]::text, \
                array_lower(('[0:2]={4,5,6}'::int[])[0:1], 1), \
                (ARRAY[[1,2],[3,4]])[2][1:2]::text, \
                (ARRAY[[1,2],[3,4]])[1:1]::text, \
                (ARRAY[[1,2],[3,4]])[2] IS NULL, \
                (ARRAY[[1,2],[3,4]])[2][1], ('[0:2]={4,5,6}'::int[])[0]",
        None,
        0,
        true,
    );

    // Act
    let batches = fixture::run_cycles("array-slice-mixed-dimensions", &[], vec![cycle]);

    // Assert
    fixture::assert_success(&batches[0]);
    assert_eq!(
        wire::data_rows(&batches[0]),
        vec![vec![
            Some("{4,5}".into()),
            Some("1".into()),
            Some("{{1,2},{3,4}}".into()),
            Some("{{1,2}}".into()),
            Some("t".into()),
            Some("3".into()),
            Some("4".into()),
        ]]
    );
}
