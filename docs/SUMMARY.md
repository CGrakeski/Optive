# Summary

- [文档中心](README.md)

# 语言用户指南

- [用户指南概览](user/README.md)
- [设计沿革](user/design-history.md)
- [上手教程](user/tutorial.md)
- [命令行手册](user/cli.md)
- [语法总览](user/syntax.md)
- [模块与标准库](user/modules.md)
- [C FFI：本机库互操作](user/c-ffi.md)
- [Python 双向互操作](user/python.md)
- [标准库手册](user/stdlib.md)
- [包管理与能力](user/packages.md)
- [文件与构建产物](user/file-formats.md)
- [并发、异常与能力](user/concurrency.md)
- [宏与高级特性](user/macros.md)
- [LSP 编辑器支持](user/lsp.md)
- [DAP 调试](user/dap.md)
- [安全与信任边界](user/security.md)
- [故障排查](user/troubleshooting.md)

# 解释器开发手册

- [开发环境与最小实验](dev/README.md)
- [总体架构](dev/architecture.md)
- [完整执行流程](dev/pipeline.md)
- [Frontend：Lexer、Parser 与 Semantic](dev/frontend.md)
- [Compiler：源码到字节码](dev/compiler.md)
- [Opcode 参考](dev/opcode-reference.md)
- [Runtime：Value 与 VM](dev/runtime.md)
- [运行时求值与语义复用](dev/runtime-evaluation.md)
- [模块运行时与环境](dev/module-runtime.md)
- [调度器与并发实现](dev/scheduler.md)
- [GC、字节码缓存与生命周期](dev/gc-cache.md)
- [JIT 编译层与 AOT 路线](dev/jit.md)
- [解释器内部 API](dev/api.md)
- [API 签名参考表](dev/api-signatures.md)

# 开发与扩展

- [测试配方](dev/testing.md)
- [扩展标准库](dev/extend/extend-stdlib.md)
- [扩展运算符](dev/extend/extend-operator.md)
- [扩展控制流](dev/extend/extend-control-flow.md)
- [CLI、LSP、DAP 与 RPC](tools.md)
- [解释器开发练习](tutorial/README.md)
- [编辑器集成开发](vscode-extension.md)
- [贡献、测试与故障定位](dev/contributing.md)
- [版本发布清单](dev/release.md)
- [Token 宏设计参考](design-token-macros.md)
- [运行时加固记录](runtime-hardening-progress.md)

# 源码速查

以下页面按源码子系统组织，适合在实现与用户手册之间快速跳转。

- [语言实现速查](dev/quick-ref/language.md)
- [标准库实现速查](dev/quick-ref/stdlib.md)
- [CLI 实现速查](dev/quick-ref/cli.md)
- [依赖解析速查](dev/quick-ref/deps.md)
- [并发实现速查](dev/quick-ref/concurrency.md)
- [FFI 实现速查](dev/quick-ref/ffi.md)
- [调试实现速查](dev/quick-ref/debug.md)
- [LSP 实现速查](dev/quick-ref/lsp.md)
- [DAP 实现速查](dev/quick-ref/dap.md)
- [Customization Packs](dev/quick-ref/custom-packs.md)
- [Customization Packs 教程](dev/quick-ref/custom-tutorial.md)
