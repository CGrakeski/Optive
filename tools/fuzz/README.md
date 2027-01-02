# lexer / parser fuzz

还包含 `bytecode`、`bundle`、`interface` 和 `execution` 目标：前三者使用生产解码器和
verifier；execution 只执行由输入生成的纯、有限循环，并设置指令预算，不执行任意
变异字节码。先从仓库根运行 `cargo run --bin fuzz-corpus` 生成合法格式种子。

```bash
# 在仓库根目录执行；cargo-fuzz 默认只查找 <workspace>/fuzz，需显式指定 --fuzz-dir
cargo +nightly fuzz run --fuzz-dir tools/fuzz bytecode -- -max_total_time=600 -timeout=5 -rss_limit_mb=2048
```

`runtime-hardening.yml` 定时对六个目标各运行十分钟并保存失败输入；另运行 ASan
生命周期专项。PR 使用 `tests/artifact_validation.rs` 的固定种子变异、截断与子进程
硬超时冒烟。发现的失败输入应最小化并加入回归测试。

默认 workspace **不**包含本目录：`libfuzzer-sys` 在 Windows 上难编，也不该进日常 `cargo test`。

## CI 冒烟（已接入）

根目录 `cargo test --test fuzz_frontend` 用固定种子 + 时间预算喂 lexer/parser，只要求不 panic / 不卡死。

## 完整 `cargo-fuzz`（Linux / nightly）

```bash
cargo install cargo-fuzz
rustup toolchain install nightly
# 在仓库根目录执行
cargo +nightly fuzz run --fuzz-dir tools/fuzz lexer
cargo +nightly fuzz run --fuzz-dir tools/fuzz parser
```

目标读任意字节，转成 lossy UTF-8 后调用 `tokenize` / `parse_program`。发现的崩溃放进 `artifacts/`（已 gitignore）。
