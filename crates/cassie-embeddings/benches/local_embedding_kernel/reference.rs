//! Independent one-shot reference for the deterministic local vector contract.

use sha2::{Digest, Sha256};

pub fn coordinates(model: &str, domain: &str, input: &str, dimensions: usize) -> Vec<f32> {
    let message = format!("{model}\0{domain}\0{input}");
    let mut values = Vec::with_capacity(dimensions);
    for counter in 0..dimensions.div_ceil(8) {
        let mut complete = message.as_bytes().to_vec();
        complete.extend_from_slice(
            &u64::try_from(counter)
                .expect("reference digest count fits u64")
                .to_be_bytes(),
        );
        let digest = Sha256::digest(&complete);
        for bytes in digest
            .as_chunks::<4>()
            .0
            .iter()
            .take(dimensions - values.len())
        {
            let fraction = u32::from_be_bytes(*bytes) >> 9;
            let coordinate = f32::from_bits(0x3F80_0000 + fraction);
            values.push((coordinate - 1.0) * 2.0 - 1.0);
        }
    }

    let squared = values
        .iter()
        .fold(0.0_f32, |sum, value| sum + value * value);
    let magnitude = squared.sqrt();
    if magnitude <= f32::EPSILON {
        values.fill(0.0);
        values[0] = 1.0;
    } else {
        for value in &mut values {
            *value /= magnitude;
        }
    }
    values
}
