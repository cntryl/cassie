#![no_main]

use cassie_storage::column_batch_format_v1::decode_column_batch_manifest_for_test;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode_column_batch_manifest_for_test(data);
});
