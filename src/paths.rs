//! 模块与包路径的轻量文本工具。
//!
//! 这些操作在语义分析、LSP、编译器与运行时里反复出现；集中在这里，
//! 避免各处重复写 `rsplit('.').next().unwrap_or(…)` 之类的微解析。

/// 点分路径的首段（`std.text.split` → `std`）。
#[must_use]
pub fn first_segment(path: &str) -> &str {
    path.split('.').next().unwrap_or(path)
}

/// 点分路径的末段（`std.text.split` → `split`）。
#[must_use]
pub fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// 拆分包限定名 `package_id:module_path`。没有 `:` 时返回 `None`。
#[must_use]
pub fn split_package_module(qualified: &str) -> Option<(&str, &str)> {
    qualified.split_once(':')
}
