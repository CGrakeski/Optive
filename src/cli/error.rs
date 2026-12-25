//! CLI 错误分类：用法错误（退出码 2）与执行失败（退出码 1）。
//!
//! handler 在参数解析/校验阶段返回 [`UsageError`]；`main` 用 [`is_usage`]
//! 判断退出码。以 `usage:` 开头的普通字符串错误也视为用法错误，作为渐进迁移的兜底。

use std::fmt;

/// 参数用法错误：未知选项、缺失/多余参数、非法值等。
#[derive(Debug)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// 构造一个退出码为 2 的用法错误。
pub fn usage(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(UsageError(message.into()))
}

/// 判断错误是否属于用法错误（退出码 2）。
pub fn is_usage(error: &(dyn std::error::Error + 'static)) -> bool {
    if error.downcast_ref::<UsageError>().is_some() {
        return true;
    }
    error.to_string().starts_with("usage:")
}
