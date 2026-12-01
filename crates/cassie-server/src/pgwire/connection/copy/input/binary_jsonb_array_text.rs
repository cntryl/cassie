//! PostgreSQL's text receive for `jsonb[]` element documents: each element's
//! text must be valid UTF-8 without NUL before the JSONB parser sees it.

/// Returns the first malformed-text error among the array's element
/// documents. A structurally malformed envelope is left to the array decoder,
/// which owns those diagnostics.
pub(super) fn first_text_error(bytes: &[u8]) -> Option<std::io::Error> {
    let mut cursor = 0_usize;
    let read = |cursor: &mut usize| -> Option<i32> {
        let end = cursor.checked_add(4)?;
        let value = i32::from_be_bytes(bytes.get(*cursor..end)?.try_into().ok()?);
        *cursor = end;
        Some(value)
    };
    let dimensions = read(&mut cursor)?;
    read(&mut cursor)?;
    if read(&mut cursor)? != 3802 || !(1..=6).contains(&dimensions) {
        return None;
    }
    let mut count = 1_usize;
    for _ in 0..dimensions {
        let length = usize::try_from(read(&mut cursor)?).ok()?;
        read(&mut cursor)?;
        count = count.checked_mul(length)?;
    }
    for _ in 0..count {
        let length = read(&mut cursor)?;
        if length == -1 {
            continue;
        }
        let end = cursor.checked_add(usize::try_from(length).ok()?)?;
        let element = bytes.get(cursor..end)?;
        cursor = end;
        if let Some((1, document)) = element
            .split_first()
            .map(|(version, rest)| (*version, rest))
        {
            if let Err(error) = super::super::super::codecs::utf8_text::decode(document) {
                return Some(error);
            }
        }
    }
    None
}
