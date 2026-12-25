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

/// 剥离 Windows `\\?\` / `\\?\UNC\` verbatim 前缀；非 Windows 原样返回。
#[must_use]
pub fn strip_windows_verbatim_str(path: &str) -> std::borrow::Cow<'_, str> {
    #[cfg(not(windows))]
    {
        std::borrow::Cow::Borrowed(path)
    }
    #[cfg(windows)]
    {
        use std::borrow::Cow;
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            Cow::Owned(format!(r"\\{rest}"))
        } else if let Some(rest) = path.strip_prefix(r"\\?\") {
            Cow::Borrowed(rest)
        } else {
            Cow::Borrowed(path)
        }
    }
}

/// [`strip_windows_verbatim_str`] 的 `PathBuf` 版本；非 Windows 原样返回。
#[must_use]
pub fn strip_windows_verbatim_path(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(not(windows))]
    {
        path
    }
    #[cfg(windows)]
    {
        let text = path.to_string_lossy().into_owned();
        let stripped = strip_windows_verbatim_str(&text);
        if stripped.as_ref() == text.as_str() {
            path
        } else {
            std::path::PathBuf::from(stripped.as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn verbatim_prefix_stripping_is_platform_aware() {
        let extended = r"\\?\C:\work\pkg";
        let unc = r"\\?\UNC\server\share\pkg";
        #[cfg(windows)]
        {
            assert_eq!(
                strip_windows_verbatim_str(extended).as_ref(),
                r"C:\work\pkg"
            );
            assert_eq!(
                strip_windows_verbatim_str(unc).as_ref(),
                r"\\server\share\pkg"
            );
            assert_eq!(
                strip_windows_verbatim_path(PathBuf::from(extended)),
                PathBuf::from(r"C:\work\pkg")
            );
            assert_eq!(
                strip_windows_verbatim_path(PathBuf::from(unc)),
                PathBuf::from(r"\\server\share\pkg")
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(strip_windows_verbatim_str(extended).as_ref(), extended);
            assert_eq!(strip_windows_verbatim_str(unc).as_ref(), unc);
            assert_eq!(
                strip_windows_verbatim_path(PathBuf::from(extended)),
                PathBuf::from(extended)
            );
        }
        assert_eq!(strip_windows_verbatim_str("/tmp/pkg").as_ref(), "/tmp/pkg");
        assert_eq!(
            strip_windows_verbatim_path(PathBuf::from("/tmp/pkg")),
            PathBuf::from("/tmp/pkg")
        );
    }
}
