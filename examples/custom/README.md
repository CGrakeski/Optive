# 定制包示例

| 目录 | `id` | 说明 |
| --- | --- | --- |
| [`zh-CN/`](zh-CN/) | `zh-CN` | 简体中文文案：当前全部 `Diag` 键 + 异常 gloss + REPL/诊断布局 |

`Custom.toml` 的 `format_version = 1`，消息键与 `src/custom/keys.rs` 对应；未键化的运行时英文原文由 Legacy 路径处理，不会出现在消息表中。

安装试用：把对应目录的 `Custom.toml` 复制到 `$OPTIVE_HOME/custom/<id>/Custom.toml`，再运行：

```powershell
Optive custom use zh-CN --global
```

也可用环境变量临时覆盖激活链：`OPTIVE_CUSTOM=zh-CN`。命令行与 `custom` 子命令说明见 [命令行手册](../../docs/user/cli.md)，键与布局的实现见 `src/custom/`。
