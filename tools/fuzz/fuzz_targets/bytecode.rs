#![no_main]
libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    if let Ok(program) = optive::bc_cache::decode_program(bytes) {
        optive::vm::validate_program(&program).expect("decoder must verify every code block");
    }
});
