# Saiku

**当前版本 1.2.0**：[安装](docs/INSTALL.md) · [发布说明](docs/releases/v1.2.0.md)。

**Saiku 是给调度者 Agent 用的派工器**：一个 Rust CLI 核心 + 一份调度者 skill +
一份模型信息库。调度者把任务书递进来，工人 Agent 在 DSH 内核里干活、少说话、
只交结构化结论与证据；调度者靠一行状态、一行回报与仓库事实决定
「接受 / 重派 / 自己看」。

产品定义与循环见 [docs/DISPATCH.md](docs/DISPATCH.md)；模型库字段与维护见
[models/README.md](models/README.md)；调度者操作手册见
[skills/saiku-dispatch/SKILL.md](skills/saiku-dispatch/SKILL.md)。

> **TUI / GUI 不在本仓。** 它们已迁往独立仓库
> [saikudeck](https://github.com/ProjectArcturius/saikudeck)，引用 Saiku 的核心并
> 通过公开接口消费。本仓只有 CLI 核心：无参数运行 `saiku` 只打印用法，不再进入
> 交互界面；`saiku-tui`、`kanesumi/`、`uwp/` 与旧 C# `saiku-dsh/` 已移出。

## 组成

| 部分 | 是什么 |
|---|---|
| `crates/saiku-core/` | 产品模型：任务、配置、结果、事件、授权、模型信息库 |
| `crates/saiku-dsh/` | DSH 适配：行式 JSON-RPC、事件投影、Remote 会话、假 SDK 对端 |
| `crates/saiku-cli/` | `saiku` 二进制：派工、探活、变更流、fallback、续跑、证据、模型查询 |
| `skills/saiku-dispatch/` | 给调度者 Agent 的操作手册（何时启动、选模型、派、盯、收） |
| `models/` | 内嵌模型信息库：价目、能力、benchmark、effort 甜点区、场景适配 |
| `agents/`、`prompts/`、`schemas/` | 默认 Agent、提示词与契约示例 |

执行内核只有 DSH：DeepSeek 走官方路由，非 DS 模型走 DSH 的 pi-ai 路由。

## 快速开始

需要 `saiku` 二进制、钉住的 DSH 运行时与 provider 凭据：

```bash
saiku --version
saiku runtime status
saiku auth ls
```

首次使用（详见 [docs/INSTALL.md](docs/INSTALL.md)）：

```bash
saiku runtime install
saiku config init
saiku auth set deepseek
```

派一件工人任务：

```bash
saiku run task.md --id fix-parser --by claude \
  --workspace /abs/repo --permission full --worktree dsh/fix-parser \
  --model deepseek/deepseek-flash --effort high \
  --accept "cargo test -p parser" --timeout 2h --detach
saiku watch fix-parser --attention --timeout 2h
saiku report fix-parser --wire
```

没有 `--accept` 时，`completed` 只表示内核正常结束，不表示行为已验证。
`saiku run "问句话"` 是普通 agent 模式（stdout 给人看），带任务书/工人参数才是
工人模式。

## 按场景选模型

模型库编进 `saiku`，离线可用；每条价目/benchmark 带来源与日期，用户经验单独标记：

```bash
saiku model recommend bulk --json
saiku model recommend hard --json
saiku model recommend vision --need vision
saiku model show deepseek/deepseek-v4.1-flash
saiku model list --family claude
saiku model scenarios
```

推荐里会给出场景 fit、建议 effort、可用路由与该场景的注意点。路由只是
「可能的路由」，本机能不能用取决于 `saiku.json` 的 provider 块与
`saiku auth ls`。本轮覆盖 DeepSeek、Gemini、Claude、GLM、Kimi 五个系列。

## 构建与测试

```bash
# 全部离线测试；test-runtime 是必需的（假 SDK 对端与测试子命令不在发布构建里）
cargo test -p saiku-core -p saiku-dsh -p saiku-cli \
    --features saiku-cli/test-runtime --offline

# 端到端离线验收：不发任何模型请求
cargo run -p saiku-cli --bin saiku --features test-runtime -- worker run \
    --config tests/fixtures/worker-offline.json \
    --task tests/fixtures/worker-task.json --format jsonl --result result.json
```

真实派工会消耗模型配额。改了代码先重编 release 再跑真实任务；`cargo test` 走
debug，两者不会互相更新。

## 目录

```text
saiku/
├── crates/
│   ├── saiku-core/        产品模型与模型信息库
│   ├── saiku-dsh/         DSH 适配与假 SDK 对端
│   └── saiku-cli/         saiku 二进制的命令面
├── models/                模型信息库（catalog.json + README）
├── skills/saiku-dispatch/ 调度者 skill
├── agents/ prompts/       默认 Agent 与提示词
├── schemas/               契约示例
├── runtime/               工人回报 DSH 插件
├── examples/ether/        Ether 派工示例
├── packaging/             Windows / Arch / Debian 打包
├── docs/                  产品定义、安装、历史记录
└── tests/fixtures/        离线夹具
```

旧 TUI/GUI 的完整源码、设计与实测记录（`saiku-tui`、`kanesumi/`、`uwp/`、
C# `saiku-dsh/`、M4/GUI 文档与任务队列）现在在
[saikudeck](https://github.com/ProjectArcturius/saikudeck)；本仓 `docs/` 里仍保留
历史阶段的产品计划与 DSH 调查记录。

## 许可证

Saiku 以 **Apache-2.0** 发布，完整文本见 [`LICENSE`](LICENSE)，第三方归属见
[`NOTICE`](NOTICE)。TUI 及其 OpenCode 移植部分已随代码迁往 `saikudeck`，其 MIT
notice 由该仓保留。
