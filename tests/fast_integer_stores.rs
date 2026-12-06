use optive::vm::Vm;

fn evaluate(source: &str) -> String {
    let mut vm = Vm::with_workers(1);
    optive::run_source_in_vm(&mut vm, source, "<integer-stores>")
        .expect("integer store program should run")
        .print_string()
}

#[test]
fn fused_integer_stores_promote_on_overflow() {
    assert_eq!(
        evaluate("var n=9223372036854775806\nloop (2) { n=n+1 }\nn"),
        "9223372036854775808"
    );
    assert_eq!(
        evaluate("var n=9223372036854775806\nvar step=1\nloop (2) { n=n+step }\nn"),
        "9223372036854775808"
    );
}

#[test]
fn integer_stores_preserve_self_aliases_and_nested_frames() {
    assert_eq!(evaluate("var n=1\nloop (4) { n=n+n }\nn"), "16");
    assert_eq!(
        evaluate("func inner(x) { var n=x\nloop (3) { n=n+1 }\nn }\nfunc outer() { var n=0\nloop (5) { n=n+inner(1) }\nn }\nouter()"),
        "20"
    );
}

#[test]
fn captured_mutable_bindings_keep_their_cell_semantics() {
    assert_eq!(
        evaluate("var n=0\nfunc bump() { n=n+1 }\nloop (3) { bump() }\nn"),
        "3"
    );
}

#[test]
fn integer_fast_stores_cannot_modify_constants() {
    let mut vm = Vm::with_workers(1);
    assert!(optive::run_source_in_vm(&mut vm, "let n=1\nn=n+1", "<integer-stores>").is_err());
}
