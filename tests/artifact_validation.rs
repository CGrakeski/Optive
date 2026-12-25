#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use optive::{
    bc_cache,
    bundle::{BundleImage, BundleModule},
    module_interface::{ModuleInterface, decode_interface, interface_digest_of},
    vm::Vm,
};
use sha2::{Digest, Sha256};

fn seeds() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let source = "export const ANSWER = 42\nANSWER";
    let bytecode = bc_cache::encode_program(&optive::compile(source).unwrap()).unwrap();
    let interface = ModuleInterface {
        format: 1,
        package_id: "__root__".into(),
        module: "src/main.tive".into(),
        source_digest: "source".into(),
        build_digest: "build".into(),
        interface_digest: interface_digest_of("__root__", "src/main.tive", &[]),
        imports: Vec::new(),
        exports: Vec::new(),
    };
    let json = serde_json::to_vec(&interface).unwrap();
    let mut bundle = BundleImage {
        compiler: env!("CARGO_PKG_VERSION").into(),
        entry_package: "__root__".into(),
        entry_module: "src/main.tive".into(),
        ..Default::default()
    };
    bundle
        .package_entries
        .insert("__root__".into(), "src/main.tive".into());
    bundle.modules.insert(
        ("__root__".into(), "src/main.tive".into()),
        BundleModule {
            interface_digest: interface.interface_digest,
            interface: json.clone(),
            bytecode: bytecode.clone(),
            dependencies: Vec::new(),
        },
    );
    bundle.validate().unwrap();
    (bytecode, json, bundle.encode().unwrap())
}

fn feed(data: &[u8]) {
    let _ = bc_cache::decode_program(data);
    let _ = decode_interface(data);
    if let Ok(image) = BundleImage::decode(data) {
        let _ = image.validate();
    }
}

#[test]
fn artifact_decoders_survive_deterministic_truncation_and_mutation() {
    let (bytecode, interface, bundle) = seeds();
    assert!(bc_cache::decode_program(&bytecode).is_ok());
    assert!(decode_interface(&interface).is_ok());
    for original in [bytecode, interface, bundle] {
        for length in 0..original.len() {
            feed(&original[..length]);
        }
        for index in 0..original.len() {
            let mut bytes = original.clone();
            bytes[index] ^= 0xff;
            // Exercise container parsing beneath the checksum as well.
            if bytes.starts_with(b"TIVB") && bytes.len() > 32 {
                let end = bytes.len() - 32;
                let checksum = Sha256::digest(&bytes[..end]);
                bytes[end..].copy_from_slice(&checksum);
            }
            feed(&bytes);
        }
    }
}

#[test]
fn interface_digest_version_and_bytecode_trailing_data_are_checked() {
    let (mut bytecode, interface, _) = seeds();
    bytecode.push(0);
    assert!(bc_cache::decode_program(&bytecode).is_err());
    let mut json: serde_json::Value = serde_json::from_slice(&interface).unwrap();
    json["format"] = 3.into();
    assert!(decode_interface(&serde_json::to_vec(&json).unwrap()).is_err());
    for text in ["1e2147483647", "1e-2147483648", "1/0"] {
        assert!(
            optive::module_interface::const_value_from_json(
                &serde_json::json!({"kind":"num", "value":text})
            )
            .is_err()
        );
    }
    json["format"] = 1.into();
    json["interface_digest"] = "forged".into();
    assert!(decode_interface(&serde_json::to_vec(&json).unwrap()).is_err());
}

#[test]
fn sized_constants_preserve_types_and_float_payloads_across_both_formats() {
    use optive::{sized::SizedNum, value::Value};
    let cases = [
        SizedNum::I8(-1),
        SizedNum::U8(255),
        SizedNum::I16(i16::MIN),
        SizedNum::U16(u16::MAX),
        SizedNum::I32(i32::MIN),
        SizedNum::U32(u32::MAX),
        SizedNum::I64(i64::MIN),
        SizedNum::U64(u64::MAX),
        SizedNum::Isize(-1),
        SizedNum::Usize(usize::MAX),
        SizedNum::F32(-0.0),
        SizedNum::F64(f64::from_bits(0x7ff8_0000_0000_0001)),
    ];
    for number in cases {
        let value = Value::Sized(number);
        let json = optive::module_interface::const_value_json(&value).unwrap();
        let restored = optive::module_interface::const_value_from_json(&json).unwrap();
        assert_eq!(restored.type_name(), value.type_name());
        assert_eq!(
            optive::module_interface::const_value_json(&restored).unwrap(),
            json
        );
        let mut program = optive::opcode::CompiledProgram::new();
        program.code.push(optive::opcode::Instruction::Push(value));
        program.hot = optive::hot_code::HotCode::encode(&program.code);
        let decoded =
            bc_cache::decode_program(&bc_cache::encode_program(&program).unwrap()).unwrap();
        let mut vm = Vm::with_workers(1);
        vm.load_program(decoded).unwrap();
        let result = vm.run().unwrap();
        assert_eq!(
            optive::module_interface::const_value_json(&result).unwrap(),
            json
        );
    }
}

#[test]
fn validation_execution_child() {
    if std::env::var_os("OPTIVE_VALIDATION_CHILD").is_none() {
        return;
    }
    for bound in [0, 1, 2, 8, 31, 64] {
        let source = format!(
            "var n = 0\nvar total = 0\nwhile (n < {bound}) {{ total = total + n\nn = n + 1 }}\ntotal"
        );
        let program = bc_cache::decode_program(
            &bc_cache::encode_program(&optive::compile(&source).unwrap()).unwrap(),
        )
        .unwrap();
        optive::vm::validate_program(&program).unwrap();
        let mut vm = Vm::with_workers(1).with_instruction_budget(10_000);
        vm.load_program(program).unwrap();
        assert_eq!(
            vm.run().unwrap().display_string(),
            (bound * (bound - 1) / 2).to_string()
        );
    }
    let mut vm = Vm::with_workers(1).with_instruction_budget(1000);
    vm.load_program(optive::compile("while (true) { }").unwrap())
        .unwrap();
    assert!(
        vm.run()
            .unwrap_err()
            .message()
            .contains("instruction budget exceeded")
    );
}

#[test]
fn generated_execution_has_instruction_budget_and_process_deadline() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "validation_execution_child", "--nocapture"])
        .env("OPTIVE_VALIDATION_CHILD", "1")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if start.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            let _ = child.wait();
            panic!("validation child exceeded hard deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
