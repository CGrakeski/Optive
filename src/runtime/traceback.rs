//! Frame / Traceback 运行时值。

use crate::value::{FieldTypeInfo, StructDef, StructInstance, Value};
use crate::vm::Vm;

use crate::shared::{Shared, SyncCell};
use std::sync::Arc;
pub const FRAME_TYPE: &str = "Frame";
pub const TRACEBACK_TYPE: &str = "Traceback";

fn frame_def() -> Arc<StructDef> {
    Arc::new(StructDef {
        display_name: FRAME_TYPE.into(),
        name: FRAME_TYPE.into(),
        base: None,
        fields: vec!["file".into(), "line".into(), "func".into(), "module".into()],
        mutable_fields: vec![false, false, false, false],
        typed: true,
        field_types: vec![
            FieldTypeInfo::default(),
            FieldTypeInfo::default(),
            FieldTypeInfo::default(),
            FieldTypeInfo::default(),
        ],
        field_defaults: Vec::new(),
        type_params: Vec::new(),
        native_layout: None,
        methods: std::collections::HashMap::new(),
        overloads: std::collections::HashMap::new(),
    })
}

fn traceback_def() -> Arc<StructDef> {
    Arc::new(StructDef {
        display_name: TRACEBACK_TYPE.into(),
        name: TRACEBACK_TYPE.into(),
        base: None,
        fields: vec!["frames".into()],
        mutable_fields: vec![false],
        typed: true,
        field_types: vec![FieldTypeInfo::default()],
        field_defaults: Vec::new(),
        type_params: Vec::new(),
        native_layout: None,
        methods: std::collections::HashMap::new(),
        overloads: std::collections::HashMap::new(),
    })
}

pub fn install(vm: &mut Vm) {
    vm.struct_defs
        .entry_or_insert_with(FRAME_TYPE.into(), frame_def);
    vm.struct_defs
        .entry_or_insert_with(TRACEBACK_TYPE.into(), traceback_def);
    vm.globals
        .or_insert_with(FRAME_TYPE.into(), || Value::type_ref(FRAME_TYPE));
    vm.globals
        .or_insert_with(TRACEBACK_TYPE.into(), || Value::type_ref(TRACEBACK_TYPE));
}

pub fn make_frame(
    file: impl Into<String>,
    line: i64,
    func: impl Into<String>,
    module: impl Into<String>,
) -> Value {
    let def = frame_def();
    Value::Struct(Arc::new(StructInstance {
        def,
        slots: SyncCell::new(vec![
            Value::Text(file.into()),
            Value::Num(crate::value::Num::Small(line)),
            Value::Text(func.into()),
            Value::Text(module.into()),
        ]),
        generic_args: Vec::new(),
    }))
}

#[must_use]
pub fn make_traceback(frames: Vec<Value>) -> Value {
    let def = traceback_def();
    Value::Struct(Arc::new(StructInstance {
        def,
        slots: SyncCell::new(vec![Value::List(Shared::new(frames))]),
        generic_args: Vec::new(),
    }))
}

pub fn capture_traceback(vm: &Vm) -> Value {
    let mut frames = Vec::new();

    for frame in vm.func_frames.iter().rev() {
        frames.push(make_frame(
            &frame.file,
            frame.line as i64,
            &frame.name,
            vm.globals
                .get("__package__")
                .map_or_else(|| "<main>".into(), |v| v.print_string()),
        ));
    }

    if frames.is_empty() {
        let file = vm.source_file.clone();
        let line = vm.current_line() as i64;
        let module = vm
            .globals
            .get("__package__")
            .map_or_else(|| "<main>".into(), |v| v.print_string());
        frames.push(make_frame(&file, line, "<module>", &module));
    }
    make_traceback(frames)
}

#[must_use]
pub fn is_traceback(val: &Value) -> bool {
    matches!(val, Value::Struct(s) if s.def.name == TRACEBACK_TYPE)
}

#[must_use]
pub fn set_exception_traceback(exc: &Value, tb: Value) -> Value {
    let Value::Struct(s) = exc else {
        return exc.clone();
    };
    let mut slots = s.slots.borrow().clone();
    if slots.len() >= 2 {
        slots[1] = tb;
    } else if slots.len() == 1 {
        slots.push(tb);
    }
    Value::Struct(Arc::new(StructInstance {
        def: s.def.clone(),
        slots: SyncCell::new(slots),
        generic_args: s.generic_args.clone(),
    }))
}

#[must_use]
pub fn get_exception_traceback(exc: &Value) -> Option<Value> {
    let Value::Struct(s) = exc else {
        return None;
    };
    if s.def.fields.len() >= 2 && s.def.fields[1] == "traceback" {
        return Some(s.slots.borrow()[1].clone());
    }
    None
}
