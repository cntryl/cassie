use std::collections::BTreeMap;

use crate::adapter::CassieError;

use super::{
    FulltextIndexMetadata, FulltextTermRecord, PersistedFulltextDocumentStats,
    PersistedFulltextPosting,
};

const POSTINGS_MAGIC: &[u8; 4] = b"FTB1";
const DOCUMENT_MAGIC: &[u8; 4] = b"FTD2";
const METADATA_MAGIC: &[u8; 4] = b"FTM1";
const TERM_MAGIC: &[u8; 4] = b"FTT1";
pub(super) const MAX_POSTING_BLOCK_BYTES: usize = 64 * 1024;

pub(super) fn encode_postings(
    postings: &[PersistedFulltextPosting],
) -> Result<Vec<u8>, CassieError> {
    let mut out = Vec::new();
    out.extend_from_slice(POSTINGS_MAGIC);
    write_varint(u64::try_from(postings.len()).unwrap_or(u64::MAX), &mut out);
    let mut previous = "";
    for posting in postings {
        let common = common_prefix_len(previous.as_bytes(), posting.document_id.as_bytes());
        let suffix = &posting.document_id.as_bytes()[common..];
        write_varint(u64::try_from(common).unwrap_or(u64::MAX), &mut out);
        write_bytes(suffix, &mut out);
        write_varint(
            u64::try_from(posting.term_frequency).unwrap_or(u64::MAX),
            &mut out,
        );
        previous = &posting.document_id;
    }
    if out.len() > MAX_POSTING_BLOCK_BYTES {
        return Err(CassieError::Execution(format!(
            "fulltext posting block exceeds {MAX_POSTING_BLOCK_BYTES} bytes"
        )));
    }
    Ok(out)
}

/// Exact encoded size of a posting block holding `postings`.
pub(super) fn encoded_postings_len(postings: &[PersistedFulltextPosting]) -> usize {
    let mut previous = "";
    let mut body = 0_usize;
    for posting in postings {
        body += encoded_posting_entry_len(previous, posting);
        previous = &posting.document_id;
    }
    4 + varint_len(postings.len()) + body
}

/// Splits sorted postings into consecutive chunks whose encoded size stays at
/// or below `target_bytes` (a chunk always holds at least one posting).
pub(super) fn chunk_postings(
    postings: &[PersistedFulltextPosting],
    target_bytes: usize,
) -> Vec<&[PersistedFulltextPosting]> {
    let target_bytes = target_bytes.min(MAX_POSTING_BLOCK_BYTES);
    let mut chunks = Vec::new();
    let mut start = 0_usize;
    let mut body_bytes = 0_usize;
    for index in 0..postings.len() {
        let previous = if index > start {
            postings[index - 1].document_id.as_str()
        } else {
            ""
        };
        let entry_bytes = encoded_posting_entry_len(previous, &postings[index]);
        let count = index - start + 1;
        if 4 + varint_len(count) + body_bytes + entry_bytes > target_bytes && index > start {
            chunks.push(&postings[start..index]);
            start = index;
            body_bytes = encoded_posting_entry_len("", &postings[index]);
        } else {
            body_bytes += entry_bytes;
        }
    }
    if start < postings.len() {
        chunks.push(&postings[start..]);
    }
    chunks
}

fn encoded_posting_entry_len(previous: &str, posting: &PersistedFulltextPosting) -> usize {
    let common = common_prefix_len(previous.as_bytes(), posting.document_id.as_bytes());
    let suffix = posting.document_id.len() - common;
    varint_len(common) + varint_len(suffix) + suffix + varint_len(posting.term_frequency)
}

fn varint_len(value: usize) -> usize {
    let bits = value.max(1).bit_width();
    usize::try_from(bits.div_ceil(7)).unwrap_or(usize::MAX)
}

/// Bound the expanded posting allocation before decoding prefix-compressed IDs.
pub(super) fn posting_decode_bytes(bytes: &[u8]) -> Result<usize, CassieError> {
    if bytes.len() > MAX_POSTING_BLOCK_BYTES {
        return Err(CassieError::Parse(
            "oversized fulltext posting block".into(),
        ));
    }
    // A reconstructed ID cannot exceed the sum of encoded suffix lengths.
    // Track UTF-8 continuation bytes in the previous ID without decoding or
    // allocating it. Earlier prefix bits survive each append.
    let mut continuations = [0_u8; MAX_POSTING_BLOCK_BYTES / 8];
    let mut cursor = Cursor::new(bytes);
    cursor.expect(POSTINGS_MAGIC)?;
    let count = cursor.read_usize()?;
    if count > cursor.remaining() / 3 {
        return Err(CassieError::Parse(
            "truncated fulltext posting block".into(),
        ));
    }
    let mut allocation = count
        .checked_mul(std::mem::size_of::<PersistedFulltextPosting>())
        .ok_or_else(accounting_overflow)?;
    let mut previous = 0;
    let mut max_id = 0;
    for _ in 0..count {
        let common = cursor.read_usize()?;
        if common > previous
            || (common < previous && continuations[common / 8] & (1 << (common % 8)) != 0)
        {
            return Err(CassieError::Parse(
                "invalid fulltext posting prefix length".into(),
            ));
        }
        let suffix = cursor.read_bytes()?;
        std::str::from_utf8(suffix)
            .map_err(|_| CassieError::Parse("invalid UTF-8 in fulltext posting ID".into()))?;
        for (index, byte) in (common..).zip(suffix.iter().copied()) {
            let mask = 1 << (index % 8);
            if byte & 0xc0 == 0x80 {
                continuations[index / 8] |= mask;
            } else {
                continuations[index / 8] &= !mask;
            }
        }
        previous = common + suffix.len();
        cursor.read_usize()?;
        allocation = allocation
            .checked_add(previous)
            .ok_or_else(accounting_overflow)?;
        max_id = max_id.max(previous);
    }
    cursor.finish()?;
    // Previous ID, current reconstruction with growth capacity, and validator carry.
    allocation
        .checked_add(max_id.checked_mul(5).ok_or_else(accounting_overflow)?)
        .ok_or_else(accounting_overflow)
}

fn accounting_overflow() -> CassieError {
    CassieError::ResourceLimit("fulltext decode accounting overflow".into())
}

pub(super) fn decode_postings(bytes: &[u8]) -> Result<Vec<PersistedFulltextPosting>, CassieError> {
    let mut cursor = Cursor::new(bytes);
    cursor.expect(POSTINGS_MAGIC)?;
    let count = cursor.read_usize()?;
    let mut postings = Vec::with_capacity(count);
    let mut previous = String::new();
    for _ in 0..count {
        let common = cursor.read_usize()?;
        if common > previous.len() || !previous.is_char_boundary(common) {
            return Err(CassieError::Parse(
                "invalid fulltext posting prefix length".to_string(),
            ));
        }
        let suffix = std::str::from_utf8(cursor.read_bytes()?)
            .map_err(|error| CassieError::Parse(format!("invalid posting id: {error}")))?;
        let mut document_id = previous[..common].to_string();
        document_id.push_str(suffix);
        let term_frequency = cursor.read_usize()?;
        postings.push(PersistedFulltextPosting {
            document_id: document_id.clone(),
            term_frequency,
        });
        previous = document_id;
    }
    cursor.finish()?;
    Ok(postings)
}

/// Encodes a document record: length, then per term its token positions
/// (count, first position, then gaps minus one). A term's frequency is its
/// position count.
pub(super) fn encode_document_stats(stats: &PersistedFulltextDocumentStats) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(DOCUMENT_MAGIC);
    write_varint(
        u64::try_from(stats.doc_length).unwrap_or(u64::MAX),
        &mut out,
    );
    write_varint(
        u64::try_from(stats.term_positions.len()).unwrap_or(u64::MAX),
        &mut out,
    );
    for (term, positions) in &stats.term_positions {
        write_bytes(term.as_bytes(), &mut out);
        write_varint(u64::try_from(positions.len()).unwrap_or(u64::MAX), &mut out);
        let mut previous: Option<u32> = None;
        for position in positions {
            let encoded = previous.map_or(*position, |previous| position - previous - 1);
            write_varint(u64::from(encoded), &mut out);
            previous = Some(*position);
        }
    }
    out
}

/// Provision decoded positions, owned term keys and scorer term-count maps.
pub(super) fn document_stat_decode_bytes(bytes: &[u8]) -> Result<usize, CassieError> {
    let mut cursor = Cursor::new(bytes);
    cursor.expect(DOCUMENT_MAGIC)?;
    cursor.read_usize()?;
    let terms = cursor.read_usize()?;
    // A term requires a length, a nonzero position count, and at least
    // one position. Reject impossible counts before computing a charge.
    if terms > cursor.remaining() / 3 {
        return Err(CassieError::Parse(
            "truncated fulltext document terms".into(),
        ));
    }
    for _ in 0..terms {
        let (_, count) = read_document_term(&mut cursor)?;
        let mut previous = None;
        for _ in 0..count {
            previous = Some(read_document_position(&mut cursor, previous)?);
        }
    }
    cursor.finish()?;
    // Every position consumes at least one encoded byte. The per-term reserve
    // covers map nodes and per-value structures, including scorer copies.
    bytes
        .len()
        .checked_mul(8)
        .and_then(|data| {
            terms
                .checked_mul(1024)
                .and_then(|nodes| data.checked_add(nodes))
        })
        .ok_or_else(accounting_overflow)
}

pub(super) fn decode_document_stats(
    bytes: &[u8],
) -> Result<PersistedFulltextDocumentStats, CassieError> {
    let mut cursor = Cursor::new(bytes);
    cursor.expect(DOCUMENT_MAGIC)?;
    let doc_length = cursor.read_usize()?;
    let count = cursor.read_usize()?;
    let mut term_counts = BTreeMap::new();
    let mut term_positions = BTreeMap::new();
    for _ in 0..count {
        let (term, position_count) = read_document_term(&mut cursor)?;
        let mut positions = Vec::with_capacity(position_count);
        let mut previous = None;
        for _ in 0..position_count {
            let position = read_document_position(&mut cursor, previous)?;
            positions.push(position);
            previous = Some(position);
        }
        let term = term.to_owned();
        term_counts.insert(term.clone(), positions.len());
        if term_positions.insert(term, positions).is_some() {
            return Err(CassieError::Parse(
                "duplicate document term in statistics".to_string(),
            ));
        }
    }
    cursor.finish()?;
    Ok(PersistedFulltextDocumentStats {
        doc_length,
        term_counts,
        term_positions,
    })
}

fn read_document_term<'a>(cursor: &mut Cursor<'a>) -> Result<(&'a str, usize), CassieError> {
    let term = std::str::from_utf8(cursor.read_bytes()?)
        .map_err(|_| CassieError::Parse("invalid UTF-8 in fulltext document term".into()))?;
    let count = cursor.read_usize()?;
    if count == 0 || count > cursor.remaining() {
        return Err(CassieError::Parse(
            "invalid fulltext document position count".into(),
        ));
    }
    Ok((term, count))
}

fn read_document_position(
    cursor: &mut Cursor<'_>,
    previous: Option<u32>,
) -> Result<u32, CassieError> {
    let invalid = || CassieError::Parse("fulltext document position out of range".into());
    let encoded = u32::try_from(cursor.read_varint()?).map_err(|_| invalid())?;
    match previous {
        None => Ok(encoded),
        Some(previous) => previous
            .checked_add(1)
            .and_then(|next| next.checked_add(encoded))
            .ok_or_else(invalid),
    }
}

pub(super) fn encode_metadata(metadata: &FulltextIndexMetadata) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(METADATA_MAGIC);
    write_varint(u64::from(metadata.version), &mut out);
    write_varint(metadata.built_generation, &mut out);
    write_varint(
        u64::try_from(metadata.total_documents).unwrap_or(u64::MAX),
        &mut out,
    );
    write_varint(
        u64::try_from(metadata.documents_with_text).unwrap_or(u64::MAX),
        &mut out,
    );
    write_varint(
        u64::try_from(metadata.total_document_length).unwrap_or(u64::MAX),
        &mut out,
    );
    write_varint(
        u64::try_from(metadata.posting_terms).unwrap_or(u64::MAX),
        &mut out,
    );
    for value in [
        &metadata.analyzer.name,
        &metadata.analyzer.tokenizer,
        &metadata.analyzer.stop_words,
        &metadata.analyzer.stemming,
    ] {
        write_bytes(value.as_bytes(), &mut out);
    }
    out.push(u8::from(metadata.analyzer.case_folding));
    out.push(u8::from(metadata.analyzer.accent_folding));
    write_varint(
        u64::try_from(metadata.analyzer.synonyms.len()).unwrap_or(u64::MAX),
        &mut out,
    );
    for (term, canonical) in &metadata.analyzer.synonyms {
        write_bytes(term.as_bytes(), &mut out);
        write_bytes(canonical.as_bytes(), &mut out);
    }
    out
}

pub(super) fn decode_metadata(bytes: &[u8]) -> Result<FulltextIndexMetadata, CassieError> {
    let mut cursor = Cursor::new(bytes);
    cursor.expect(METADATA_MAGIC)?;
    let version = cursor.read_u32()?;
    let built_generation = cursor.read_varint()?;
    let total_documents = cursor.read_usize()?;
    let documents_with_text = cursor.read_usize()?;
    let total_document_length = cursor.read_usize()?;
    let posting_terms = cursor.read_usize()?;
    let name = cursor.read_string()?;
    let tokenizer = cursor.read_string()?;
    let stop_words = cursor.read_string()?;
    let stemming = cursor.read_string()?;
    let case_folding = cursor.read_bool()?;
    let accent_folding = cursor.read_bool()?;
    let synonym_count = cursor.read_usize()?;
    let mut synonyms = BTreeMap::new();
    for _ in 0..synonym_count {
        let term = cursor.read_string()?;
        let canonical = cursor.read_string()?;
        synonyms.insert(term, canonical);
    }
    cursor.finish()?;
    Ok(FulltextIndexMetadata {
        version,
        built_generation,
        total_documents,
        documents_with_text,
        total_document_length,
        posting_terms,
        analyzer: cassie_search::analyzer::AnalyzerConfig {
            name,
            tokenizer,
            case_folding,
            stop_words,
            stemming,
            accent_folding,
            synonyms,
        },
    })
}

pub(super) fn encode_term_record(record: &FulltextTermRecord) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(TERM_MAGIC);
    write_varint(
        u64::try_from(record.block_count).unwrap_or(u64::MAX),
        &mut out,
    );
    write_varint(
        u64::try_from(record.posting_count).unwrap_or(u64::MAX),
        &mut out,
    );
    out
}

pub(super) fn decode_term_record(bytes: &[u8]) -> Result<FulltextTermRecord, CassieError> {
    let mut cursor = Cursor::new(bytes);
    cursor.expect(TERM_MAGIC)?;
    let record = FulltextTermRecord {
        block_count: cursor.read_usize()?,
        posting_count: cursor.read_usize()?,
    };
    cursor.finish()?;
    Ok(record)
}

fn common_prefix_len(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left, right)| left == right)
        .count()
}

fn write_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    write_varint(u64::try_from(bytes.len()).unwrap_or(u64::MAX), out);
    out.extend_from_slice(bytes);
}

fn write_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).expect("masked varint byte") | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final varint byte"));
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn expect(&mut self, expected: &[u8]) -> Result<(), CassieError> {
        if self.read_exact(expected.len())? == expected {
            Ok(())
        } else {
            Err(CassieError::Parse(
                "invalid fulltext binary record".to_string(),
            ))
        }
    }

    fn read_usize(&mut self) -> Result<usize, CassieError> {
        usize::try_from(self.read_varint()?)
            .map_err(|_| CassieError::Parse("fulltext integer overflow".to_string()))
    }

    fn read_u32(&mut self) -> Result<u32, CassieError> {
        u32::try_from(self.read_varint()?)
            .map_err(|_| CassieError::Parse("fulltext integer overflow".to_string()))
    }

    fn read_string(&mut self) -> Result<String, CassieError> {
        String::from_utf8(self.read_bytes()?.to_vec())
            .map_err(|error| CassieError::Parse(format!("invalid fulltext string: {error}")))
    }

    fn read_bool(&mut self) -> Result<bool, CassieError> {
        match self.read_exact(1)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CassieError::Parse("invalid fulltext boolean".to_string())),
        }
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], CassieError> {
        let len = self.read_usize()?;
        self.read_exact(len)
    }

    fn read_varint(&mut self) -> Result<u64, CassieError> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = self.read_exact(1)?[0];
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(CassieError::Parse("fulltext varint overflow".to_string()))
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], CassieError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or_else(|| CassieError::Parse("fulltext offset overflow".to_string()))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| CassieError::Parse("truncated fulltext record".to_string()))?;
        self.offset = end;
        Ok(value)
    }

    fn finish(self) -> Result<(), CassieError> {
        if self.offset == self.bytes.len() {
            Ok(())
        } else {
            Err(CassieError::Parse(
                "trailing fulltext record bytes".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refs #2046.
    #[test]
    fn should_reject_malformed_utf8_before_computing_posting_decode_bytes() {
        // Arrange
        let bad_suffix = b"FTB1\x01\x00\x01\xff\x01";
        let split_inherited_prefix = b"FTB1\x03\x00\x02\xc3\xa9\x01\x02\x01x\x01\x01\x01y\x01";

        // Act
        let outcomes =
            [bad_suffix.as_slice(), split_inherited_prefix.as_slice()].map(posting_decode_bytes);

        // Assert
        for outcome in outcomes {
            assert!(matches!(outcome, Err(CassieError::Parse(_))));
        }
    }

    /// Refs #2046.
    #[test]
    fn should_reject_impossible_posting_count_before_computing_allocation() {
        // Arrange
        let mut bytes = POSTINGS_MAGIC.to_vec();
        write_varint(u64::MAX, &mut bytes);

        // Act
        let outcome = posting_decode_bytes(&bytes);

        // Assert
        assert!(matches!(outcome, Err(CassieError::Parse(_))));
    }

    #[test]
    fn should_encode_current_version_fulltext_metadata() {
        // Arrange
        let metadata = FulltextIndexMetadata {
            version: super::super::STATE_VERSION,
            built_generation: 2,
            total_documents: 1,
            documents_with_text: 1,
            total_document_length: 3,
            posting_terms: 2,
            analyzer: cassie_search::analyzer::AnalyzerConfig::default(),
        };

        // Act
        let encoded_metadata = encode_metadata(&metadata);

        // Assert
        assert_eq!(&encoded_metadata[..4], b"FTM1");
        assert_eq!(
            decode_metadata(&encoded_metadata).expect("decode fulltext metadata"),
            metadata
        );
    }

    #[test]
    fn should_roundtrip_fulltext_term_record() {
        // Arrange
        let record = FulltextTermRecord {
            block_count: 3,
            posting_count: 70_000,
        };

        // Act
        let encoded = encode_term_record(&record);
        let mut truncated = encoded.clone();
        truncated.pop();

        // Assert
        assert_eq!(&encoded[..4], b"FTT1");
        assert_eq!(decode_term_record(&encoded).expect("decode term"), record);
        assert!(decode_term_record(&truncated).is_err());
    }

    #[test]
    fn should_roundtrip_prefix_compressed_postings() {
        // Arrange
        let postings = vec![
            PersistedFulltextPosting {
                document_id: "document-0001".to_string(),
                term_frequency: 2,
            },
            PersistedFulltextPosting {
                document_id: "document-0002".to_string(),
                term_frequency: 5,
            },
        ];

        // Act
        let encoded = encode_postings(&postings).expect("encode postings");
        let decoded = decode_postings(&encoded).expect("decode postings");

        // Assert
        assert_eq!(decoded, postings);
        assert_eq!(&encoded[..4], b"FTB1");
        assert!(encoded.len() <= MAX_POSTING_BLOCK_BYTES);
    }

    #[test]
    fn should_roundtrip_binary_document_stats() {
        // Arrange
        let stats = PersistedFulltextDocumentStats {
            doc_length: 4,
            term_counts: BTreeMap::from([("alpha".to_string(), 3), ("beta".to_string(), 1)]),
            term_positions: BTreeMap::from([
                ("alpha".to_string(), vec![0, 2, 7]),
                ("beta".to_string(), vec![4]),
            ]),
        };

        // Act
        let encoded = encode_document_stats(&stats);
        let decoded = decode_document_stats(&encoded).expect("decode document stats");

        // Assert
        assert_eq!(decoded, stats);
        assert_eq!(&encoded[..4], b"FTD2");
    }

    fn numbered_postings(count: usize) -> Vec<PersistedFulltextPosting> {
        (0..count)
            .map(|index| PersistedFulltextPosting {
                document_id: format!("document-{index:08}"),
                term_frequency: 1,
            })
            .collect()
    }

    #[test]
    fn should_cap_large_posting_blocks() {
        // Arrange
        let postings = numbered_postings(30_000);

        // Act
        let chunks = chunk_postings(&postings, MAX_POSTING_BLOCK_BYTES);

        // Assert
        assert!(chunks.len() > 1);
        assert!(chunks
            .iter()
            .all(|chunk| encoded_postings_len(chunk) <= MAX_POSTING_BLOCK_BYTES));
        assert!(chunks
            .iter()
            .all(|chunk| encode_postings(chunk).expect("encode chunk").len()
                == encoded_postings_len(chunk)));
        assert_eq!(chunks.concat(), postings);
    }

    #[test]
    fn should_chunk_to_the_requested_target_size() {
        // Arrange
        let postings = numbered_postings(10_000);
        let target = 8 * 1024;

        // Act
        let chunks = chunk_postings(&postings, target);

        // Assert
        assert!(chunks.len() > 1);
        assert!(chunks
            .iter()
            .all(|chunk| encoded_postings_len(chunk) <= target));
        assert_eq!(chunks.concat(), postings);
    }
}
