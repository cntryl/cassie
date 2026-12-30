#![no_main]

use cassie_storage::column_batch_format_v1::decode_column_chunk;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode_column_chunk(data);
});
