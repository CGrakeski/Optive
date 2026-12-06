#![no_main]
use sha2::{Digest, Sha256};
libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    if let Ok(image) = optive::bundle::BundleImage::decode(bytes) {
        let _ = image.validate();
    }
    // Preserve one checksum-valid path so mutations can explore the payload.
    if bytes.starts_with(b"TIVB") && bytes.len() >= 48 && bytes.len() <= 1024 * 1024 {
        let mut repaired = bytes.to_vec();
        let end = repaired.len() - 32;
        let checksum = Sha256::digest(&repaired[..end]);
        repaired[end..].copy_from_slice(&checksum);
        if let Ok(image) = optive::bundle::BundleImage::decode(&repaired) {
            let _ = image.validate();
        }
    }
});
