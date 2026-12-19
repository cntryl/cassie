//! Rows per storage page for the streamed exact vector scans.
//!
//! Each page holds its decoded vector components in flight until the rows are scored, so the
//! page is sized to keep that in-flight charge near a byte target instead of scaling it with
//! the executor batch size.

use std::mem::size_of;

const EXACT_PAGE_BYTE_TARGET: usize = 1 << 20;
const EXACT_DECODED_BYTES_PER_COMPONENT: usize = 512;
const EXACT_PAGE_ROWS_MAX: usize = 256;

const DIRECT_PAGE_BYTE_TARGET: usize = 1 << 20;
/// Per-row bookkeeping beyond the vector buffer.
const DIRECT_ROW_OVERHEAD_BYTES: usize = 256;
const DIRECT_PAGE_ROWS_MAX: usize = 256;

/// Rows per page for the generic exact scan, whose decoded JSON components are charged per row.
#[must_use]
pub fn exact_page_rows(dimensions: usize) -> usize {
    let row_bytes = dimensions
        .saturating_mul(EXACT_DECODED_BYTES_PER_COMPONENT)
        .max(1);
    (EXACT_PAGE_BYTE_TARGET / row_bytes).clamp(1, EXACT_PAGE_ROWS_MAX)
}

/// Rows per page for the direct scan, which charges four bytes per packed `f32` component.
#[must_use]
pub fn direct_page_rows(dimensions: usize) -> usize {
    let row_bytes = dimensions
        .saturating_mul(size_of::<f32>())
        .saturating_add(DIRECT_ROW_OVERHEAD_BYTES);
    (DIRECT_PAGE_BYTE_TARGET / row_bytes).clamp(1, DIRECT_PAGE_ROWS_MAX)
}

#[cfg(test)]
mod tests {
    use super::exact_page_rows;

    #[test]
    fn should_size_exact_pages_to_the_in_flight_byte_target() {
        // Arrange
        let widths = [1usize, 3, 384, 1_536, 16_000];

        // Act
        let pages = widths.map(exact_page_rows);

        // Assert
        assert_eq!(pages, [256, 256, 5, 1, 1]);
    }
}
