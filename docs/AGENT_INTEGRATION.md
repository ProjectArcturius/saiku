# Agent 派工与监视接入

> **2026-12-11**：产品范围收窄为派工器，skill 已重写（何时启动、先查环境、缺则问用户再装、
> 盯工用 `saiku watch --attention`、收工读 `report --wire`、断线用 `resume`）。
> 当前契约以 [DISPATCH.md](DISPATCH.md) 与 [SKILL.md](../skills/saiku-dispatch/SKILL.md) 为准；
> 本文档余下内容只作历史参考。

2026-10-21：仓库提供 [saiku-dispatch SKILL](../skills/saiku-dispatch/SKILL.md)。
它把 `--by`、验收、授权、退出码和事实/模型陈述的区分集中给外部 Agent；不把这些约定塞进每次提示词。
将整个 `skills/saiku-dispatch` 目录复制到调用方 Agent 的技能目录即可；各宿主的安装方式以宿主文档为准。
也可直接把 SKILL.md 作为外部主控的派工参考。源码发行包包含该技能，本轮不改用户全局技能配置。

Release 另附 `saiku-1.0.0-dispatch-skill.tar.gz` 与 `SHA256SUMS-skills.txt`。
校验后解压，把 `saiku-dispatch/` 整个目录放入调用方的技能目录；SKILL.md 应直接位于该目录内。

## MCP 能补强什么

可以用 MCP 减少外部 Agent 与监控程序对 CLI 文本的误读，并降低状态变化的发现延迟。
它本身不能让模型的完成声明更可信，也不能替代进程存活、验收结果和按时间计算的健康状态。
现有 `saiku serve --stdio` 是 GUI 会话服务，不实现 MCP；**下述接口是建议，尚未实现**。

建议先做只读适配层，直接复用 `crates/arc-deck-cli/src/status.rs` 的 health / exit_code 判定，
以及 commands.rs 的 report 事实来源。不要启动另一个 DSH 或 follow 冷会话来实现监控。

| 建议接口 | 用途 |
|---|---|
| `saiku_status` / `saiku_list` | 返回结构化状态、health、派工关系、activity、notice 与最后错误 |
| `saiku_report` | 返回验收/改动/提交等采集事实及单独标注的模型陈述 |
| `saiku_events(task_id, cursor, limit)` | 按持久游标增量读取，返回下一游标、是否还有数据和截断/缺口信息 |
| 任务状态 resource + 订阅 | 通知客户端重新取快照；断线后用游标补读并去重 |

每次状态响应应附 `observed_at`（目标主机的观测时间）、`host`、原始 heartbeat_at / progress_at、
判定阈值，以及能区分重跑的运行标识。PID 必须与启动时间一起使用，避免复用误判。
远程监控的健康计算放在目标主机；客户端分别呈现通信中断与任务失败，不用两机时钟差推断死活。
事件订阅之外仍需定时重新算健康：监工死后不会再有状态更新，通知不可能自行证明进程存活。
跨主机任务身份需包含 host 与状态根，不能只凭 task_id 合并节点。

当前 CLI 已支持 status/report JSON，但批量 status 输出 JSONL 且整体返回 0；不存在的任务或尚无结果的
report 可能输出文字。MCP 应提供明确的结构化错误与字段契约，不能把 subprocess stdout 一律当作 JSON。

MCP 协议版本必须在实现时钉定并测试：
[2026-07-28 resources 规范](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/docs/specification/2026-07-28/server/resources.mdx)
使用 subscriptions/listen；[2025-11-25 schema](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/schema/2025-11-25/schema.ts)
使用 resources/subscribe。不能混用两代的订阅协议。
这些机制可传递结构化结果和资源更新，具体健康语义仍由 Saiku 定义。

`run` / `cancel` 可后续作为显式写工具加入，但必须继承现有权限和授权边界；
只读监视默认不开放任意 shell 或模型调用。MCP 也不取代 SKILL：协议定义可调用能力，技能说明何时派工、如何验收。
