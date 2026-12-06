#![no_main]
libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    let _ = optive::module_interface::decode_interface(bytes);
    // Also reach const decoding after mutations to a digest-covered export.
    if bytes.len() <= 1024 * 1024 {
        if let Ok(mut interface) =
            serde_json::from_slice::<optive::module_interface::ModuleInterface>(bytes)
        {
            interface.interface_digest = optive::module_interface::interface_digest_of(
                &interface.package_id,
                &interface.module,
                &interface.exports,
            );
            if let Ok(encoded) = serde_json::to_vec(&interface) {
                let _ = optive::module_interface::decode_interface(&encoded);
            }
        }
    }
});
