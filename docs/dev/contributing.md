# 贡献指南

## 开发流程

1. 从 `main` 创建主题分支，先阅读相关源码、测试与文档；
2. 修改实现时同步补充/更新测试；影响用户行为或开发流程时同步更新 `docs/`；
3. 提交前运行下方检查，确认 `git diff` 只包含预期改动；
4. 一个提交聚焦一个主题；性能优化请附带同一机器的前后测量，不要只给绝对耗时。

执行层包含 baseline JIT，默认 `OPTIVE_JIT=auto`；仓库使用 **Rust 2024 edition**（Rust 1.95+），主包与 `crates/python*` 保持一致。

## 提交前检查

```powershell
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
cargo run --locked --bin api-reference -- --check
mdbook build docs
```

慢测试（`-- --ignored`）、GC 并发模式、Python 互操作与 fuzz 冒烟属于 CI 或专项检查，选择方式见[测试指南](testing.md)。完整 CI 定义在 `.github/workflows/`：

| 工作流 | 触发 / 内容 |
| --- | --- |
| `ci.yml` | Linux lint（rustfmt、clippy、API 参考检查）；Windows/Linux/macOS 测试与 ignored 冒烟；GC 并发正确性；CLI 自检夹具；release 构建冒烟；`cargo audit`；CycloneDX SBOM 与许可证检查 |
| `runtime-hardening.yml` | 默认/最小/`mn` feature 组合检查与运行时回归；定时六目标 fuzz 与 ASan 专项 |
| `python.yml` | Windows/Linux/macOS × CPython 3.12–3.15 的互操作验证与 wheel 构建 |
| `native-python-cost.yml` | 关闭 Python 与默认配置的原生性能配对回归检查 |
| `docs.yml` | `docs/book.toml` 存在时构建 mdBook，并在 `main` 推送或手动触发时发布 GitHub Pages |
| `release.yml` | `v*` 标签或手动触发：构建 Linux x86_64/aarch64、macOS x86_64/arm64、Windows x86_64 的 release 二进制；互操作与原生性能检查作为发布门槛；tag 运行时发布 GitHub Release（含校验和与构建来源证明），手动触发仅上传 artifact |
| `generic-release.yml` | `v*` 标签或手动触发：构建 Windows/macOS/Linux x86_64 的 `Optive` 与通用 abi3 Python 后端，按 `Optive` + `python/abi3/` 布局上传目录 artifact `optive-x86_64-generic-{windows,macos,linux}`（GitHub 下载时自动补 `.zip`） |

## 代码约定

- **语义优先**：解释器是参考语义；JIT、缓存、特化、内联必须保持结果、错误类型与副作用顺序一致；
- **单一来源**：
  - 内建与 `std` 签名只在 `src/api_registry.rs` 维护，并运行 `cargo run --bin api-reference` 更新签名表；
  - 版本约束只在 `src/semver.rs` 实现，CLI 与库都直接引用 `crate::semver`；
  - 模块接口、字节码缓存、Bundle 的版本常量集中在 `src/versions.rs`；
- **显式边界**：`src/lib.rs` 是库 API；`src/cli/` 属于二进制侧。新增二进制必须在 `Cargo.toml` 的 `[[bin]]` 中显式登记（`autobins = false`）；`main.rs` 保持为轻量分发层，执行、包命令、构建参数与共享输出分别放入 `cli/{run_cmd,package_cmd,build_options,status}.rs`；
- **错误与诊断**：使用 `RuntimeError` / 诊断辅助提供 `file:line:column`、错误码与可操作提示，不吞掉失败或伪造成功状态；
- **能力检查**：新增文件、网络、进程、FFI 或 Python 操作前，在 `runtime/caps.rs` 对应检查点校验，并补充沙箱/权限测试；
- **unsafe 与平台代码**：尽量限制在 FFI / Python / 平台边界，并写明安全前提；Android 不链接 `libffi` 的差异由条件编译处理；
- **Rust 2024 写法**：优先使用 let-chains、`as_chunks` 和新标准库命名；`std::env::set_var/remove_var` 在 2024 edition 中为 unsafe，只能在测试/启动边界使用并确保串行与恢复；`unsafe fn` 内部的不安全操作写显式 `unsafe {}` 块；导出 C ABI 符号使用 `#[unsafe(no_mangle)]`；Optive 关键字以 `src/frontend/token.rs` 的 `KEYWORDS` 为准，编辑器语法高亮由 `python tools/gen-tm-keywords.py` 从该表生成；
- **测试命名与隔离**：测试临时目录使用唯一名称并在退出时清理；依赖环境变量的测试显式设置/恢复；并发顺序断言固定 `workers=1` 或使用同步原语。

## 文档约定

- `docs/` 只保留真实存在且与实现一致的页面；新增/移动页面时同步 `docs/SUMMARY.md` 与 `docs/README.md`；
- 命令、环境变量、路径必须能在当前仓库中找到实现或脚本；不要复制整段帮助文本或指向未跟踪的本机路径；
- 设计契约（例如 token 宏）与用户教程分开维护；临时缺陷报告与复盘草稿不提交到仓库，结论提炼进测试或设计文档；
- 生成文档（API 签名表）只通过 `cargo run --locked --bin api-reference` 更新；
- 文档站点由 `docs/book.toml` 配置，构建产物在 `target/book/`；Markdown 本地链接应可解析。

## 仓库卫生

- 不要提交 `target/`、`Optive.cache`、`.optive/`、示例的生成锁文件、基准结果目录、个人 IDE/代理配置或本机环境脚本；
- `.cargo/config.toml` 将 Cargo 与测试临时目录固定到 `target/`，避免系统临时目录不可写导致链接/测试失败；
- 项目级生成物写入 `.gitignore`；仅本机使用、不适合进入团队共享配置的文件放入 `.git/info/exclude`（该文件不被 Git 跟踪）；
- 不要手改生成的 `.tivc` / `.tivi` / `.tivb` 或 API 签名表；需要时通过工具重新生成。

## 版本与内部格式

当前版本为 0.2.0。字节码、缓存、Bundle 与 embedding API 的内部格式版本统一为 `1`；修改格式时同步更新编码器、解码器、校验器、fuzz 种子与相关测试，缓存与构建产物需要时直接清理重建。包版本由 `Cargo.toml` 管理，发布标签为 `v*`，发布流程见 `.github/workflows/release.yml` 与 `.github/workflows/generic-release.yml`。

## 报告问题

提供最小复现、`Optive --version`、操作系统/架构、复现命令与完整错误输出；涉及并发、GC 或 JIT 时注明 `OPTIVE_WORKERS`、`OPTIVE_GC_MODE`、`OPTIVE_JIT` 与 `OPTIVE_JIT_TRACE` 设置。安全敏感问题请避免在公开 issue 中粘贴凭据或本机敏感路径。
