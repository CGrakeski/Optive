#![no_main]
libfuzzer_sys::fuzz_target!(|bytes: &[u8]| {
    // Execute generated, pure, bounded kernels only. Arbitrary mutated bytecode
    // may name native builtins; a structural verifier is not an effect sandbox.
    let bound = usize::from(bytes.first().copied().unwrap_or(0));
    let source =
        format!("var n = 0\nvar sum = 0\nwhile (n < {bound}) {{ sum = sum + n\nn = n + 1 }}\nsum");
    let compiled = optive::compile(&source).expect("generated source");
    let encoded = optive::bc_cache::encode_program(&compiled).expect("encode");
    let program = optive::bc_cache::decode_program(&encoded).expect("decode and verify");
    let mut vm = optive::vm::Vm::with_workers(1).with_instruction_budget(20_000);
    vm.load_program(program).expect("verified program");
    let actual = vm.run().expect("generated kernel terminates");
    assert_eq!(
        actual.display_string(),
        (bound * bound.saturating_sub(1) / 2).to_string()
    );
});
