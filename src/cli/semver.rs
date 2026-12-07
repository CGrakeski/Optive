//! 兼容壳：版本约束的唯一实现已下沉到 `crate::semver`。
//!
//! 保留本模块是为了让 `super::semver::…` 的既有引用继续工作；
//! 新代码请直接使用 `crate::semver`。

pub use crate::semver::*;
