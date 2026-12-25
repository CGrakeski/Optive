//! `std.csv` 解析与序列化。

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Value, ValueKey};
use crate::vm::Vm;

use super::{builtin, expect_arity, expect_text, submodule};

// --- std.csv ---

/// `parse(text, opts?)`：`opts.header`（默认 true）控制首行是否为字段名。
/// 有表头 → 返回 dict 列表；无表头 → 返回 list 列表。
fn csv_parse(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "csv.parse requires at least 1 argument",
        ));
    }
    let text = expect_text("csv.parse", args, 0)?;
    // 默认 header=true；仅当 opts.header 显式为 false 时关闭。
    let header = match args.get(1) {
        Some(Value::Dict(d)) => !matches!(
            d.borrow().get(&ValueKey::Text("header".into())),
            Some(Value::Bool(false))
        ),
        _ => true,
    };

    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(header)
        .flexible(true)
        .from_reader(text.as_bytes());
    let rows: Vec<Vec<String>> = rdr
        .records()
        .map(|r| r.map_err(|e| crate::error::RuntimeError::value_err(format!("csv parse: {e}"))))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .map(|r| r.iter().map(std::string::ToString::to_string).collect())
        .collect();

    if header {
        let headers = rdr
            .headers()
            .map_err(|e| crate::error::RuntimeError::value_err(format!("csv headers: {e}")))?
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>();
        let out: Vec<Value> = rows
            .iter()
            .map(|row| {
                let mut d = DictMap::new();
                for (i, h) in headers.iter().enumerate() {
                    let v = row.get(i).map_or("", std::string::String::as_str);
                    d.insert(ValueKey::Text(h.clone()), Value::Text(v.to_string()));
                }
                Value::Dict(Shared::new(d))
            })
            .collect();
        Ok(Value::List(Shared::new(out)))
    } else {
        let out: Vec<Value> = rows
            .iter()
            .map(|row| {
                Value::List(Shared::new(
                    row.iter().map(|s| Value::Text(s.clone())).collect(),
                ))
            })
            .collect();
        Ok(Value::List(Shared::new(out)))
    }
}

fn csv_stringify(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("stringify", args, 1)?;
    let rows = match &args[0] {
        Value::List(list) => list.borrow().clone(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "csv.stringify expects a list of rows (each row a list)",
            ));
        }
    };
    let mut wtr = csv::Writer::from_writer(vec![]);
    for row in rows {
        let cells: Vec<String> = match row {
            Value::List(list) => list
                .borrow()
                .iter()
                .map(crate::runtime::value::Value::print_string)
                .collect(),
            Value::Tuple(t) => t
                .iter()
                .map(crate::runtime::value::Value::print_string)
                .collect(),
            other => {
                return Err(crate::error::RuntimeError::type_err(format!(
                    "csv.stringify row must be list/tuple, got {}",
                    other.type_name()
                )));
            }
        };
        wtr.write_record(&cells)
            .map_err(|e| crate::error::RuntimeError::value_err(format!("csv.stringify: {e}")))?;
    }
    let data = wtr
        .into_inner()
        .map_err(|e| crate::error::RuntimeError::value_err(format!("csv.stringify: {e}")))?;
    Ok(Value::Text(String::from_utf8(data).map_err(|e| {
        crate::error::RuntimeError::value_err(format!("csv.stringify: {e}"))
    })?))
}

pub(super) fn build_csv_module() -> Shared<ModuleObject> {
    submodule(
        "csv",
        &[
            ("parse", builtin(csv_parse)),
            ("stringify", builtin(csv_stringify)),
        ],
    )
}
