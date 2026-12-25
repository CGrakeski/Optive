//! 语言与内部格式标识。
//!
//! 1.x 之前无需向后兼容，内部格式和 API 编号统一固定为 1；
//! 破坏性修改不递增编号，旧缓存和构建产物需要时直接重新生成。
//! 解释器 Cargo 包发布版本独立管理。

/// 当前语言语义版本（主.次）。
pub const LANGUAGE_VERSION: &str = "0.2";
/// `.tivc` 磁盘格式标识；1.x 之前固定为 1。
pub const BYTECODE_FORMAT_VERSION: u16 = 1;
/// 编译缓存标识；1.x 之前固定为 1，不随语义或布局修改递增。
pub const COMPILER_CACHE_REVISION: u16 = 1;
/// 编译器语义修订号：格式号保持 1，但可见性/类型/错误处理等语义变化时递增，
/// 用于自动隔离旧 `.tivc` / `.optive/build`，避免继续复用按旧规则生成的字节码。
pub const COMPILER_SEMANTICS_REVISION: u32 = 2;
/// `.tivb` 容器格式标识；1.x 之前固定为 1。
pub const BUNDLE_FORMAT_VERSION: u32 = 1;
/// `.tivi` 模块接口格式；1.x 之前固定为 1。
pub const INTERFACE_FORMAT_VERSION: u32 = 1;
/// embedding facade 标识；1.x 之前固定为 1。
pub const EMBED_API_VERSION: u16 = 1;

#[must_use]
pub fn bytecode_cache_version() -> String {
    format!(
        "lang={LANGUAGE_VERSION};bc={BYTECODE_FORMAT_VERSION};compiler={COMPILER_CACHE_REVISION};semantics={COMPILER_SEMANTICS_REVISION}"
    )
}

/// `requires_optive` 约束：`1.2.3` 或 `>=1.2.3`。
///
/// 版本号解析与比较统一交给 `crate::semver`，不再在 lib 里维护第二套三元组解析。
pub fn satisfies_requires_optive(req: &str, current: &str) -> Result<bool, String> {
    let current = crate::semver::parse_version(current)?;
    let req = crate::semver::parse_req(req)?;
    match req {
        // `requires_optive` 只接受精确版本或 `>=`；其余约束形式不在契约内。
        crate::semver::VersionReq::Exact(_)
        | crate::semver::VersionReq::Cmp {
            op: crate::semver::CmpOp::Ge,
            ..
        } => Ok(req.matches(&current)),
        _ => Err("`requires_optive` only accepts an exact version or `>=`".to_string()),
    }
}

pub fn language_compatible(declared: &str) -> bool {
    let declared = declared.trim();
    declared == LANGUAGE_VERSION || declared.starts_with(&format!("{LANGUAGE_VERSION}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_identity_includes_semantic_revision() {
        let current = bytecode_cache_version();
        let legacy = format!("lang={LANGUAGE_VERSION};bc={BYTECODE_FORMAT_VERSION}");
        assert_ne!(current, legacy);
        assert!(current.contains(&format!("compiler={COMPILER_CACHE_REVISION}")));
        assert!(current.ends_with(&format!("semantics={COMPILER_SEMANTICS_REVISION}")));
    }

    #[test]
    fn requires_optive_exact_and_ge() {
        assert!(satisfies_requires_optive("0.2.0", "0.2.0").unwrap());
        assert!(!satisfies_requires_optive("0.3.0", "0.2.0").unwrap());
        assert!(satisfies_requires_optive(">=0.2.0", "0.2.1").unwrap());
        assert!(!satisfies_requires_optive(">=0.3.0", "0.2.0").unwrap());
    }

    #[test]
    fn language_minor_matches() {
        assert!(language_compatible("0.2"));
        assert!(language_compatible("0.2.0"));
        assert!(!language_compatible("0.1"));
    }
}
