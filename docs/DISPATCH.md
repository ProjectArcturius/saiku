# Saiku 派工：产品定义与循环（2026-12-11 重置）

本文取代 [PRODUCT_PLAN](PRODUCT_PLAN.md) 中「桌面 GUI / harness 套壳」那一侧的范围，是当前
**唯一**的产品定义入口。旧路线（UWP / Kanesumi / 协议层 / TUI）迁往独立仓库 `saikudeck`：
它引用 saiku 的核心，提供 TUI 与 GUI 两种方案，**进度暂缓**；本仓只做派工器。

## 0. 一句话

Saiku 是**给调度者 Agent 用的派工器**：一个 Rust CLI 核心 + 一份 skill 文档。
调度者（Claude Code / Codex / DSH 里的 lead）通过命令行把活派给工人 Agent，
工人低报、少语、只交证据；调度者靠一条变更流和一行机器可读回报决定
「接受 / 重派 / 自己看」。

用户 2026-12-11 的动机，原文意思：**DeepSeek V4.1 Flash 码字能力很强，说人话的能力很差**
（典型是「鱼八股」：难听、表达效率极低、容易惹恼用户）。工人交出去的本来就不该是文章，
而是一个**准的取舍**。所以这一版把工人侧的上报行为压到接近零。

## 1. 组成与边界

| 部分 | 是什么 | 不是什么 |
|---|---|---|
| `saiku`（Rust CLI） | 调度核心：派工、探活、变更流、fallback、续跑、证据采集 | 不是 GUI、不是 IDE、不是第二个执行内核 |
| `skills/saiku-dispatch/SKILL.md` | 给调度者 Agent 的操作手册：何时启动、先查环境、缺则问用户、如何派、如何盯、如何收 | 不是提示词堆、不授予权限 |
| `models/catalog.json` | 模型信息库：价目、能力、benchmark、effort 甜点区、场景适配；编进二进制，用 `saiku model` 查询 | 不是自动抓取的实时榜单，不替你配 provider 凭据 |
| DSH 内核 | 唯一的执行层（模型循环、工具、沙箱） | Saiku 不重写 provider 与工具 |

**不做**（本轮明确挂起）：桌面 GUI、harness 会话套壳、TUI、协议层新适配、
MCP server。TUI / GUI 的代码已迁往独立仓库 `saikudeck`；本仓不再有 `saiku-tui`、
`kanesumi/`、`uwp/` 或 C# `saiku-dsh/`，`saiku` 无参数不再进入 TUI。

### 1.1 模型信息库：派工时按场景选模型

调度者不再只凭「上次那条路由」派活。模型库按**场景**给候选、推荐 effort，
并记录每条价目/benchmark 的来源日期：

```bash
saiku model recommend bulk --json          # 走量
saiku model recommend hard --json          # 复杂长程
saiku model recommend vision --need vision # 硬过滤：能读图/视频
saiku model show deepseek/deepseek-v4.1-flash
saiku model scenarios
```

数据分三层，**不要混**：

1. **事实**：上下文、模态、价目、benchmark（带 `source` / `as_of`）；
2. **经验**：`style`、`dispatch.notes`、`sources[kind=user-experience]`；
3. **决策**：`dispatch.fit` 的 1–5 分与 `efforts.by_scenario` 的推荐档。

本轮记录 DeepSeek、Gemini、Claude、GLM、Kimi 五个系列。用户对 DeepSeek V4.1 Flash
的经验（「说话不好听但 agent 能力强，适合走量，开 high effort」）写进库里，
skill 据此把 `bulk` 场景优先指向它、把 `writing` 场景避开它。库的维护与字段说明见
[`models/README.md`](../models/README.md)。

## 2. Skill 契约（调度者 Agent 侧）

### 2.1 何时启动

只有用户**明确提出**下列任一意思时才加载并执行主内容：

- 用 `saiku` / 让 saiku 派活；
- 「多 agent 协作」「派出工人」「让工人去做」「并行做这几件事」等同义要求；
- 用户把一件活标成 `swarm` / `zerg`（含 `swarming` / `zerging`，不限词性）并要求着手或继续；
- 用户给了一份任务书并要求「派出去做」。

否则**不启动**。用户只是在讨论方案、问 saiku 是什么、或让你自己改代码时，
不加载这份 skill，也不跑 `saiku`。

`swarm` / `zerg` 是工作状态标记，不是新 CLI 子命令：`swarm` 默认把当前活拆成多条
Saiku 派工并行跑；`zerg` 以 swarm 为基线，把模型、effort、并发 / 候选数、时长与复核
拉到可行上限（目标 10× swarm）。具体识别与调用见 SKILL §2.0，仍受用户指定与真实并发
上限约束。

### 2.2 启动前必须做的三件事

1. **探测环境**：`saiku --version`、`saiku runtime status`、`saiku auth ls`。
   任一缺失就停 —— 缺什么报什么，不读、不打印 `auth.json`。
2. **缺 saiku 时必须问用户**：不得自行安装、不得 `cargo install`、不得改 PATH。
   用一条明确的问句：「这台机器上没有 saiku，要我按 `docs/INSTALL.md` 装吗？」
   用户同意后才按宿主环境执行安装（Windows / Arch / 源码三种路径见 INSTALL）。
3. **确认派工范围**：workspace、允许的授权级别、要不要 worktree、验收命令。
   不在未授权目录上派工；不替用户决定提交与推送。

安装不是 skill 的默认动作，是**用户批准后的补偿动作**。用户拒绝就停止，不找替代方案。

### 2.3 派工参数（已实现）

```bash
saiku run <任务书.md> --id <id> --by <谁> --workspace <目录> \
  --permission full --worktree dsh/<id> \
  --model <provider>/<model> --effort <级别> \
  --accept "<验收命令>" --timeout 2h --detach
```

- `--model` / `--effort` 是用户给的模型与强度。**工人不能在任务中途换模型**
  （`initialize` 时钉住），所以换模型 = 开新 attempt / 新任务。
- 每件工人任务**必须**带 `--accept`。没有验收的 `completed` 只表示内核正常结束。
- 有交件物时带 `--deliverable <路径>`（可重复，相对 workspace）。收尾时 Saiku 检查
  文件存在且非空，缺了判 `blocked`（`DELIVERABLE_MISSING`），正文说不说「已生成」不算。
- `--by` 只记关系，不进授权。

### 2.4 盯工（这是本次修的核心）

派工后**不要**每隔几秒手动 `status`。用：

```bash
saiku watch <id> --attention --timeout 2h
```

- 只在「干到别处了」时打一行（状态、工具、计数、错误码变化）；
  心跳与计时不计入变化，否则它就是一个刷屏的轮询。
- 终态或监工确认死亡时退出；加 `--attention` 时，卡住 / 正在报错 / 等人决定也退出。
- 退出码与 `status` 相同，调度者按码分支即可。

`saiku status --all` 仍然用于「一眼看全部」，不是盯单件。

### 2.5 收工

```bash
saiku report <id> --wire     # 一行，给模型读
saiku report <id>            # 人要看时再读，事实与模型陈述分开
```

调度者只读 `--wire` 一行；需要细节才读完整 `report` 或 `final-message.md`。

## 3. 循环为什么曾经断（实测判断）

用户 2026-12-11 的原话是「调度者经常不知道工人干哪里了，要我手动 check」。
代码层面不是没有信息，是**信息没有被推到该看的人面前**：

| 现状（修前） | 后果 |
|---|---|
| `status.json` 每秒可能变，但没有「变了才说」的出口 | 调度者要么高频轮询（烧上下文），要么隔很久看一次（错过卡住） |
| 活动摘要只有工具名 + 80 字命令 | 知道在跑 `cargo test`，不知道进行到哪一步、还剩什么 |
| 卡住 / 通知（`notice`）只写在文件里 | 要等调度者主动看才发现，发现时已经晚了几分钟到几十分钟 |
| 终态报告是 1–4 KB 的散文 | 调度者模型每次都要重新解析，还要自己判断哪句是结论 |

本轮改动：

1. **`saiku watch`**：变更流 + `--attention` 提前退出（`status::fingerprint`）。
2. **`report --wire`**：一行 `k=v` 记录，目标 ≤ 240 字节。
3. **工人回报契约**（§6）：正文只留一个 `<saiku:result>` 块，Saiku 解析成结构化字段。
4. **schema 上留了位置**：`TaskResult.wire`，缺席即「没按契约给」，不猜。

**仍然缺的**（如实记）：工人内部的 todo/计划还没有进 `status.json`。DSH 的 todo 工具
在真实事件里的形状没有实测过，按「不编造位置」的纪律先不做；要做需要先抓一帧真实
`tool/call` 的 `todo` 参数，再把 `plan` 字段加进 `status.json`。

## 4. Fallback：三层，各管各的

| 层 | 触发 | 谁做 | 现状 |
|---|---|---|---|
| 1. 请求级重试 | 429 / 5xx / 网络抖动 | DSH 的 `llm-retry`（步边界） | 已有，Saiku 不叠一层 |
| 2. 同路由重跑 | 卡死（`STALLED`）、工具调用被当正文（`TOOL_CALL_AS_TEXT`） | Saiku 的 attempt 循环 | 已有，`max_attempts`（缺省 3） |
| 3. 换路由 | **可重试**的模型失败（限流 / 5xx / 网络） | Saiku 的 fallback 链 | **本轮新增** |

配置：

```json
{
  "model": "opencode-go/deepseek-v4.1-flash",
  "worker": {
    "fallback_models": ["deepseek/deepseek-flash"]
  }
}
```

- 备用路由在**派工前**就解析、校验（连密钥一起取），写错就在派工那一秒以 64 退出，
  不会等主路由烧完配额才发现备份也是错的。
- 只对**可重试**类生效。`MODEL_QUOTA_EXHAUSTED` / `MODEL_AUTH` / `MODEL_ROUTE` /
  `MODEL_CONTEXT_LENGTH` 换一家不会变好，**不换** —— 由调度者改配置。
- 每次换路由开**新 attempt**（新 DSH 会话），不是热切换：`initialize` 时路由就钉住了。
  工作区成果留着给下一次接手，所以**不是 exactly-once**。
- 换路由会消耗 attempt 次数；用尽后按最后一类的码收尾，`retryable` 如实写进 status。

## 5. 断线：谁死谁活

| 场景 | 现状 | 证据 / 做法 |
|---|---|---|
| **调度者进程断了** | 工人继续跑 | `--detach` 起的是独立进程组（Unix `process_group(0)`；Windows `CREATE_BREAKAWAY_FROM_JOB + CREATE_NO_WINDOW`），且派工进程的标准句柄不继承。调度者退出不牵连监工与运行时。 |
| **监工（saiku worker）被 kill** | 运行时可能成孤儿 | `saiku cancel <id>` 在确认监工不在时按 `runtime_pid` 收整棵进程树 |
| **工人断了、想接着做** | **本轮新增 `saiku resume <id>`** | 不换目录：旧 `result.json` / `status.json` 改名留档，`attempt` 接着算，指令尾部加「先看 git status / git log 再接着做」 |
| **想从头重跑** | `saiku run … --rerun` | 旧目录整体改名留档，`task_id` 不变 |

`resume` 的判据：

- 还在跑（`ok/busy/stalled`）→ 拒绝，先 `cancel` 或 `watch`；
- 已完成 → 拒绝，重跑请用 `--rerun`（续跑只接没做完的）；
- 没有 `config.json`/`task.json` → 拒绝（那条路是 `worker run` 直接跑的，无法复现授权）。

## 6. 工人 → 调度者：说机器话

### 6.1 为什么改

调度者也是模型。它要的只有六个事实：做没做成、动了什么、拿什么证明、下一步、
风险、要不要人定。散文把这些埋进几百字，读的人要花同等 token 重新解析，
而且**措辞会被当成结论**（「已完成」「应该没问题」）。

外部同类方案的存在说明这不是孤例：

- [TOON](https://ieeexplore.ieee.org/document/11578959) 把结构化数据换成缩进/表格，
  在 5,016 次评测里同时降 token、升理解准确率（73.9% vs JSON 69.7%）；
- [SILLP](https://zenodo.org/records/16928874)、
  [CSTL](https://zenodo.org/records/20484557)、
  [DRIXL](https://pypi.org/project/drixl/)、
  [OVI cards](https://pypi.org/project/ovi-cards/0.1.0/)、
  [AICL](https://pypi.org/project/aicl-lang/) 都在做「给 agent 之间的最小信号格式」。

它们共同的结论与我们一致：**固定字段 + 短值 + 无客套**。不共同的是形状 ——
其中多数要引入新语法或解析器。

### 6.2 我们的取舍

**只要求一个块，不要求整条消息是 JSON。** 让长任务的每条消息都只能 JSON 会干扰
工具调用与推理；收尾时才收紧形状，成本最低。块外文字仍然整份写进
`final-message.md`，人要看时看得到。

**不用 TOON**：收益主要在「大而均匀的数组」（表格类数据），而工人结论是
6 个短字段、每类 ≤ 12 项；为这点数据引入一套缩进语法，解析与模型遵从成本
都不划算。**不用全新符号语言**（SILLP/CSTL/AICL）：那要求调度者与工人同时
换语言，而双方本来就是通用模型，JSON 片段是它们训练里最熟的形状。

### 6.3 契约

工人完成时**调用 `saiku_report` 工具**（Saiku 给每个工人任务注入的 DSH 薄插件）：

```json
{"ok":true,"did":"一句话","files":["~src/a.rs"],"tests":["cargo test -p x=0"],"next":[],"risk":[],"ask":[]}
```

工具把契约变成执行层约束，而不是提示词约束：

- 参数按固定 JSON Schema 校验，写错会被 DSH 拒，模型能在本轮内重试；
- 调用后 `concludeTurn()` 立即结束本轮；
- 之后任何工具调用被 guard 拒掉 —— **不能「报完又改」**；
- 参数原子写进 `SAIKU_REPORT_PATH`（任务目录的 `wire.json`），监工收尾时读取。

插件没装上（旧运行时、插件激活失败）时退回正文里的文本块：

```text
<saiku:result>{"ok":true,"did":"…","files":[],"tests":[],"next":[],"risk":[],"ask":[]}</saiku:result>
```

- `did` ≤ 60 字；`files` 前缀 `+`/`~`/`-`；`tests` 是「实际跑过的命令=退出码」；
- `ask` 非空 → Saiku 判 `blocked`（`WORKER_ASKED`），**不允许问完顺便宣布成功**；
  验收没过但 `ask` 非空也升级成 `blocked`（2026-12-11 真机实测：沙箱 `grantWrite`
  失败让 shell 起不来，工人写 `ask` 请人修环境 —— 这时该做的不是重派）；
  模型侧真失败（`MODEL_*`）不升级。
- 两种形式都缺席 → `result.wire = null` + 一条 `unverified`，摘要退回原文
  （不判失败，但要留痕）。

解析在 `core::wire`（有单测：围栏、坏 JSON、空块、换行夹紧），工具产物是
`result.artifacts` 里的 `wire` 一项。

### 6.4 调度者读到的一行

```text
fix-parser completed 12m att1/3 acc=2/2 com=2 | OK did="修好筛选" files=~src/a.rs,+tests/a.rs tests=cargo test=0
```

失败时多两个字段：

```text
fix-parser failed 31m att3/3 acc=1/2 com=0 code=ACCEPTANCE_FAILED retry=0 | NO did="改完但测试没过" risk="边界用例仍失败"
```

- `acc=通过/总数`、`com=` 提交数、`att=` 运行次数；
- `code=` 是 §6.5.6 的稳定原因码，`retry=0/1` 是「再派一次有没有意义」的建议；
- `wire=missing` 表示工人没按契约交块，调度者需要自己读 `final-message.md`。
- **`OK` / `NO` 由 Saiku 按终态给，不由工人的 `wire.ok` 决定**。实测踩过：
  交付物缺失时工人仍写 `ok:true`，一行里出现 `blocked … | OK` 的自相矛盾。

### 6.5 任务书也压

skill 里给调度者一份紧凑模板，替代五段式散文：

```text
GOAL  一句话目标（可验收）
TOUCH 允许改的路径
ACCEPT 原样执行的验收命令（可多条）
OUT   要交的文件路径（没有就不写）
DONE  判定完成的观察项
NO    明确不要做的事
```

`saiku run` 会把 `--accept` 追加成「必须原样执行」的指令段。**不解析 Markdown 的
「验证」段去猜命令** —— 猜错就是假通过。

### 6.6 交件：文件，不是消息

“交件报告”不走进消息。约定是：

1. 调度者用 `--deliverable docs/report.md` 声明路径（任务书的 `OUT` 行同一件事）；
2. `saiku run` 把这段追加进指令（「把成品写到这些路径，不要只在回答里贴内容」）；
3. 工人写文件，正文仍只交 `<saiku:result>` 块，`files` 里带 `+docs/report.md`；
4. 收尾时 Saiku 检查**文件存在且非空**；缺了 → `DELIVERABLE_MISSING` → `blocked`
   （只把路径记进 `artifacts`，不编造内容）；
5. 调度者/用户直接打开文件、看 diff、归档；`report` 里没有全文。

如果交件是**给用户看的说明**，那一段由调度者写，不由工人写 —— 工人只提供
`did/files/tests/risk` 与验收证据。这是把“工人说人话”彻底移出关键路径的地方。

## 7. DSH 的多 agent 协作：拿什么、不拿什么

核实自本机 DSH 安装（Desktop profile，`dsh-agent-team` / `dsh-tool-subagent` /
`dsh-tool-workflow` 的 README 与源码目录）。

| DSH 的做法 | 对我们的价值 |
|---|---|
| 子 agent 结束**推送完成通知**给父 agent，父 agent 结束本轮等通知，而不是 sleep/轮询 | **直接采纳**：`watch` 就是这个原则的进程外版本。调度者不需要忙等。 |
| 委派工具返回 `started subagent <name>`，**不返回结果**；结果走通知 | 采纳：`--detach` 已经这样（返回 started），但我们的通知是文件 + watch，跨进程可用 |
| 子 agent 各自有限深（`maxDepth`，缺省 1）；到限就提示直接做 | 采纳到 skill：默认不让工人再派工人（Saiku 没有嵌套派工） |
| Team 的共享任务板用 **CAS + revision**，过期更新不能覆盖新状态 | 采纳思路：我们的 `status.json` 原子替换 + 终态只写一次，已经是弱化版；不做 task board |
| workflow 返回**结构化 JSON**，中间子 agent 消息不进父上下文 | **正是我们要的**：`<saiku:result>` 是它的轻量版，且不需要调度者与工人同进程 |
| 模型选择在子 agent 创建时钉住，中途不能热换 | 与我们一致（`initialize` 钉路由） |

**不拿**：Team 的单进程内存任务板（不跨机、不跨进程）、write-scope 只提示不拦截、
成员不会自动释放 owner、`subagent_fork` 共享上下文（工人要的是干净上下文）。
这些恰好是 Saiku 的差异点所在：**跨进程、可断线、可续跑、低成本高并发**。

## 8. 落地清单与未做项

已落地（有测试）：

- `core::wire`：契约块解析、长度夹紧、`ask` 语义；
- 工人提示词 `prompts/worker-output.md`（只进 worker 档）；
- `result.wire` + `report --wire` 一行（`OK/NO` 由终态决定，见 §6.4）；
- `saiku watch`（变更流 / `--attention`）；
- `saiku resume`（留档 + 次数接着算 + 续跑说明 + 先收孤儿运行时）；
- `--deliverable`（交件物：指令里点名、收尾检查存在且非空、缺了 `blocked`）；
- **`saiku_report` DSH 工具**（`runtime/saiku-report.mjs`）：每任务注入，schema 校验 +
  `concludeTurn` + 工具 guard；`wire.json` 优先于文本块，是 `artifacts` 里的 `wire`；
- `worker.fallback_models`（派工前校验 + 可重试失败换路由）；
- `attempt_base`（`resume` 的次数衔接）；
- **模型信息库**（`models/catalog.json` + `saiku-core::models`）：内置五个系列 17 个
  模型条目，`saiku model list / show / recommend / scenarios`；`recommend` 按场景
  返回候选与推荐 effort，`--need` 做能力硬过滤；
- 夹具场景 `wire` / `wire-ask`，端到端覆盖「块 → 投影 → wire → report」与 `ask → blocked`；
- 测试：core 113 · 契约 7 · dsh 128 · cli 单测 56 · cli 端到端 51，全绿。
  2026-12-18 起 TUI/GUI 迁往 `saikudeck`；TUI 的 253 个测试在那边全绿，
  不再计入本仓的测试数。

未做 / 未验证：

- `status.json` 的 `plan`（工人 todo）—— 缺真实事件样本，先不做；
- `watch` 的跨机 `--json` 消费端（ssh 上跑远端 `saiku watch` 即可，未专门测）；
- fallback 只在夹具与单测里验证过**选择逻辑**，没有用真实 429 跑过一次；
- `resume` 对「监工被强杀、运行时成孤儿」的任务：先 `cancel` 收树，再 `resume`；
  两条一起用的真实场景未跑；
- Windows 与 Arch 两侧都**没有**在新改动上做真实模型派工（要配额，需用户同意）。

### 8.1 2026-12-11 真机实测（Windows，deepseek 官方路由）

三件真实任务，模型 `deepseek/deepseek-flash`，DSH 0.2.1-alpha.2：

| 任务 | 结果 | 说明了什么 |
|---|---|---|
| `live-3`：追加一行到 notes.txt | completed，13 s，`acc=1/1` | **工人只交了契约块，块外一个字都没有**；`files/tests` 与 Saiku 独立采集的验收一致 |
| `live-5`：同一任务，插件版 | completed，12 s，`acc=1/1` | 工人调用 `saiku_report`，`wire.json` 由插件写下，`final-message.md` **为空** |
| `live-report`：写 5 行报告到 docs/report.md | completed，12 s，交付物存在且被 `artifacts` 记录 | 交件走文件，`report --wire` 里只有路径与事实 |
| `live-2`：同样的任务但 `--permission workspace` | failed（`ACCEPTANCE_FAILED`） | Windows 上 DSH 的 `grantWrite` 失败（`SetNamedSecurityInfoW Win32 5`），**所有 shell 工具起不来**；工人写 `ask` 请人修环境 |

由此修了两处：

1. `ask` 与「验收失败」同时出现时，终态升级成 `blocked`（原来的实现只在 `completed`
   时看 `ask`）—— 否则调度者会去重派，而该做的是人修环境；
2. Windows 上 `--permission workspace` 在部分目录（如 `D:\`）可能直接让 shell 不可用，
   派工时无法预知。**先确认工作区 ACL 能让 DSH 授权**，否则用 `--permission full`
   或换一个 ACL 可继承的目录。

另外：`opencode-go` 的密钥在 2026-12-11 已 `api_key_expired`（401），
官方 `deepseek` 路由可用。机器上的旧密钥需要重新配置 —— 这不是 Saiku 的 bug。
