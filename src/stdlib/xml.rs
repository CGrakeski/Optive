//! `std.xml` 解析、序列化与转义。

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Value, ValueKey};
use crate::vm::Vm;

use super::{builtin, expect_arity, expect_text, submodule};

// --- std.xml ---

/// XML 元素 → dict：`{tag, attrs, text, children}`。
/// `text` 为直接文本内容（trimmed）；`children` 为子元素 dict 列表。
fn xml_element_to_value(node: roxmltree::Node) -> Value {
    let mut d = DictMap::new();
    d.insert(
        ValueKey::Text("tag".into()),
        Value::Text(node.tag_name().name().to_string()),
    );
    // 属性
    let mut attrs = DictMap::new();
    for a in node.attributes() {
        attrs.insert(
            ValueKey::Text(a.name().to_string()),
            Value::Text(a.value().to_string()),
        );
    }
    d.insert(
        ValueKey::Text("attrs".into()),
        Value::Dict(Shared::new(attrs)),
    );
    // 直接文本 + 子元素
    let mut text = String::new();
    let mut children = Vec::new();
    for child in node.children() {
        if child.is_element() {
            children.push(xml_element_to_value(child));
        } else if child.is_text() {
            text.push_str(child.text().unwrap_or(""));
        }
    }
    let trimmed = text.trim().to_string();
    d.insert(
        ValueKey::Text("text".into()),
        if trimmed.is_empty() {
            Value::None
        } else {
            Value::Text(trimmed)
        },
    );
    d.insert(
        ValueKey::Text("children".into()),
        Value::List(Shared::new(children)),
    );
    Value::Dict(Shared::new(d))
}

fn xml_parse(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("parse", args, 1)?;
    let s = expect_text("parse", args, 0)?;
    let doc = roxmltree::Document::parse(&s)
        .map_err(|e| crate::error::RuntimeError::value_err(format!("xml parse: {e}")))?;
    Ok(xml_element_to_value(doc.root_element()))
}

const XML_MAX_DEPTH: usize = 64;

fn xml_stringify(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("stringify", args, 1)?;
    Ok(Value::Text(xml_value_to_string(&args[0], 0)?))
}

fn xml_value_to_string(v: &Value, depth: usize) -> Result<String> {
    if depth >= XML_MAX_DEPTH {
        return Err(crate::error::RuntimeError::value_err(
            "xml.stringify: document exceeds maximum nesting depth",
        ));
    }
    let Value::Dict(d) = v else {
        return Err(crate::error::RuntimeError::type_err(
            "xml.stringify expects a dict {tag, attrs, text, children}",
        ));
    };
    let d = d.borrow();
    let tag = match d.get(&ValueKey::Text("tag".into())) {
        Some(Value::Text(s)) if !s.is_empty() => s.clone(),
        _ => {
            return Err(crate::error::RuntimeError::value_err(
                "xml.stringify: missing text field `tag`",
            ));
        }
    };
    if !xml_tag_is_valid(&tag) {
        return Err(crate::error::RuntimeError::value_err(format!(
            "xml.stringify: invalid tag `{tag}`"
        )));
    }
    let mut out = String::new();
    out.push('<');
    out.push_str(&tag);
    if let Some(Value::Dict(attrs)) = d.get(&ValueKey::Text("attrs".into())) {
        for (k, val) in attrs.borrow().iter() {
            let key = match k {
                ValueKey::Text(s) => s.as_str(),
                _ => continue,
            };
            let vs = match val {
                Value::Text(s) => s.clone(),
                Value::None => continue,
                other => other.print_string(),
            };
            out.push(' ');
            out.push_str(key);
            out.push_str("=\"");
            out.push_str(&xml_escape_attr(&vs));
            out.push('"');
        }
    }
    let text = match d.get(&ValueKey::Text("text".into())) {
        Some(Value::Text(s)) => s.as_str(),
        _ => "",
    };
    let children = match d.get(&ValueKey::Text("children".into())) {
        Some(Value::List(l)) => l.borrow().clone(),
        Some(Value::Tuple(t)) => t.iter().cloned().collect(),
        _ => Vec::new(),
    };
    if text.is_empty() && children.is_empty() {
        out.push_str("/>");
        return Ok(out);
    }
    out.push('>');
    if !text.is_empty() {
        out.push_str(&xml_escape_text(text));
    }
    for child in children {
        out.push_str(&xml_value_to_string(&child, depth + 1)?);
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push('>');
    Ok(out)
}

/// XML Name：ASCII 字母/`_` 开头；可含数字/`-`；至多一个 `:`（前缀/本地名各自合法）。
fn xml_tag_is_valid(tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    let mut saw_colon = false;
    let mut at_name_start = true;
    for c in tag.chars() {
        if c == ':' {
            if saw_colon || at_name_start {
                return false;
            }
            saw_colon = true;
            at_name_start = true;
            continue;
        }
        if at_name_start {
            if !(c.is_ascii_alphabetic() || c == '_') {
                return false;
            }
            at_name_start = false;
            continue;
        }
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return false;
        }
    }
    !at_name_start
}

fn xml_escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_escape_attr(s: &str) -> String {
    xml_escape_text(s)
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(super) fn build_xml_module() -> Shared<ModuleObject> {
    submodule(
        "xml",
        &[
            ("parse", builtin(xml_parse)),
            ("stringify", builtin(xml_stringify)),
        ],
    )
}
