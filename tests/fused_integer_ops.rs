use optive::{ExceptionKind, run_source_in_vm, vm::Vm};

fn evaluate(source: &str) -> String {
    run_source_in_vm(&mut Vm::with_workers(1), source, "<integer-fusions>")
        .expect("integer fusion program should run")
        .print_string()
}

#[test]
fn local_arithmetic_preserves_aliases_and_overflow_promotion() {
    for (operation, a, b, expected) in [
        ("+", "9223372036854775807", "1", "9223372036854775808"),
        ("-", "-9223372036854775808", "1", "-9223372036854775809"),
        ("*", "9223372036854775807", "2", "18446744073709551614"),
        ("%", "-9223372036854775808", "-1", "0"),
        ("%", "-7", "3", "2"),
        ("%", "7", "-3", "-2"),
    ] {
        for store in ["var out=7\nout=a {op} b\nout", "a {op} b"] {
            let body = store.replace("{op}", operation);
            assert_eq!(
                evaluate(&format!(
                    "func calculate(a,b) {{ {body} }}\ncalculate({a},{b})"
                )),
                expected
            );
        }
    }
    assert_eq!(
        evaluate("func calculate(a,b) { a=a*b\nb=a+b\na+b }\ncalculate(3,4)"),
        "28"
    );
    assert_eq!(evaluate("func double(a) { a=a+a\na }\ndouble(8)"), "16");
}

#[test]
fn immediate_arithmetic_handles_full_width_constants_and_python_remainders() {
    assert_eq!(
        evaluate("func f(a) { var x=3\nx=(a*2)%9223372036854775807\nx }\nf(9223372036854775807)"),
        "0"
    );
    assert_eq!(evaluate("func f(a) { var x=3\nx=(a*2)%-3\nx }\nf(7)"), "-1");
    assert_eq!(evaluate("func f(a) { var x=3\nx=(a*2)%3\nx }\nf(-7)"), "1");
    assert_eq!(
        evaluate("func f(a,b) { (a%b)==0 }\nf(-9223372036854775808,-1)"),
        "true"
    );
}

#[test]
fn fused_branches_handle_every_predicate_and_mutating_bounds() {
    for (a, b) in [(2, 3), (3, 3), (4, 3)] {
        for (op, expected) in [
            ("<", a < b),
            ("<=", a <= b),
            (">", a > b),
            (">=", a >= b),
            ("==", a == b),
            ("!=", a != b),
        ] {
            assert_eq!(
                evaluate(&format!(
                    "func compare(a,b) {{ if (a {op} b) {{ true }} else {{ false }} }}\ncompare({a},{b})"
                )),
                expected.to_string()
            );
        }
    }
    assert_eq!(
        evaluate("func f(n) { var i=0\nwhile(i<n) { i=i+1\nn=n-1 }\n[i,n] }\nf(5)"),
        "[3, 2]"
    );
    assert_eq!(
        evaluate("func f(n) { var i=0\nwhile(i<n) { i=n }\ni }\nf(9223372036854775808)"),
        "9223372036854775808"
    );
}

#[test]
fn shared_cells_and_noninteger_protocols_keep_their_semantics() {
    assert_eq!(
        evaluate("func f(a) { var out=[]\nout=a*3\nout }\nf(5)"),
        "15"
    );
    assert_eq!(
        evaluate("func f(a) { var out=[]\nout=(a*2)%7\nout }\nf(5)"),
        "3"
    );
    assert_eq!(
        evaluate(
            "func factory() { var out=[]\nfunc update(a) { out=a*2\nout }\nfunc read() { out }\n[update,read] }\nlet f=factory()\nf[0](5)\nf[1]()"
        ),
        "10"
    );
    assert_eq!(
        evaluate(
            "func factory() { var x=7\nfunc advance() { x=x*3\nx=(x+1)%13\nx }\nadvance }\nvar advance=factory()\n[advance(),advance(),advance()]"
        ),
        "[9, 2, 7]"
    );
    assert_eq!(
        evaluate(
            "func f() { var n=5\nvar i=0\nfunc shrink() { n=n-1 }\nwhile(i<n) { i=i+1\nshrink() }\n[i,n] }\nf()"
        ),
        "[3, 2]"
    );
    assert_eq!(
        evaluate(
            "struct Box { var value\nfunc __mul__(self,n) { self.value*n } }\nfunc f(a,b) { var out=0\nout=a*b\nout }\nf(Box(7),3)"
        ),
        "21"
    );
    assert_eq!(
        evaluate("func f(a,b) { var out=0\nout=a*b\nout }\nf(1.5,2)"),
        "3"
    );
}

#[test]
fn errors_leave_stores_unexecuted_and_keep_the_original_location() {
    let mut vm = Vm::with_workers(1);
    let error = run_source_in_vm(
        &mut vm,
        "func f(a,b) {\nvar out=7\nout=a%b\nout\n}\nf(1,0)",
        "<integer-fusions>",
    )
    .unwrap_err();
    assert_eq!(error.kind(), ExceptionKind::ZeroDivision);
    assert!(error.message().contains("line 3"), "{error}");
    let value = run_source_in_vm(
        &mut Vm::with_workers(1),
        "func f(a) { let out=7\nout=a*2\nout }\nf(3)",
        "<integer-fusions>",
    )
    .unwrap_err();
    assert!(value.message().contains("const"));
    assert_eq!(
        evaluate("var out=7\ntry { out=(1+2)%0 } catch(e: ZeroDivisionError) {}\nout"),
        "7"
    );
}

#[test]
fn integer_loops_work_on_multiple_scheduler_workers() {
    let source = "func calculate(n) { var i=0\nvar x=1\nwhile(i<n) { x=(x*3)%97\ni=i+1 }\nx }\nlet a=go calculate(1000)\nlet b=go calculate(1000)\n(await a)==(await b)";
    for workers in [1, 4] {
        assert_eq!(
            run_source_in_vm(&mut Vm::with_workers(workers), source, "<integer-fusions>")
                .unwrap()
                .print_string(),
            "true"
        );
    }
}
