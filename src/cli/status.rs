//! 项目执行与包命令共用的状态输出。

use super::color;
use super::manifest::Project;
use super::repo_meta;
use super::resolve::EnsureResult;

/// 打印项目标题、版本与可选描述（写入 stderr，保持脚本 stdout 干净）。
pub(crate) fn print_project_header(project: &Project) {
    let ver = repo_meta::project_version_label(&project.root);
    let headline = match ver {
        Some(v) => format!(
            "Project {} {} ({})",
            project.manifest.package.name,
            v,
            project.root.display()
        ),
        None => format!(
            "Project {} ({})",
            project.manifest.package.name,
            project.root.display()
        ),
    };
    color::status_line(&headline);
    if let Some(desc) = &project.manifest.package.description {
        if !desc.is_empty() {
            color::status_line(desc);
        }
    }
}

/// 打印依赖确保阶段安装/复用的包。
pub(crate) fn print_ensure_report(ensured: &EnsureResult) {
    if !ensured.report.installed.is_empty() {
        color::status_line(&format!(
            "Installed: {}",
            ensured.report.installed.join(", ")
        ));
    }
    if !ensured.report.reused.is_empty() {
        color::status_line(&format!(
            "Reused packs: {}",
            ensured.report.reused.join(", ")
        ));
    }
}
