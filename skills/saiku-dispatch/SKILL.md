---
name: saiku-dispatch
description: Dispatch coding work to Saiku worker agents and follow it to a decision. Load when the user explicitly asks to use Saiku, to dispatch/delegate to workers, or for multi-agent work, or marks work with swarm/swarming or zerg/zerging; never installs anything without the user's approval.
---

# Saiku 派工

Saiku 是**派工器**：你（调度者）把任务派给工人 Agent，工人干活、少说话、
只交结构化的结论与证据；你按一行状态与一行回报决定「接受 / 重派 / 自己看」。

## 0. 什么时候才用

只有用户**明确提出**下面任一意思时才执行本 skill 的主内容：

- 「用 saiku」「让 saiku 去派」「派个工人」「让工人做」；
- 「多 agent 协作」「并行做这几件事」「派出去做」；
- 用户把一件活说成 `swarm` / `zerg`（含 `swarming` / `zerging`，不限词性），要你着手或继续做；
- 用户给了一份任务书并要求派工。

用户只是在问 saiku 是什么、讨论方案、或让你自己改代码时，**不要**加载或执行本 skill。

## 1. 启动前：先查环境，缺了先问，绝不擅自装

按顺序跑（只读）：

```bash
saiku --version
saiku runtime status
saiku auth ls          # 只列名字，不读、不打印 auth.json
```

出现任何一种情况就**停下**并问用户，不要自己修：

| 情况 | 你要说的话 |
|---|---|
| `saiku` 命令不存在 | 「这台机器上没有 saiku。要我按 saiku 的安装文档装吗？」 |
| 运行时没装 | 「DSH 运行时没有安装。要我执行 `saiku runtime install` 吗？」 |
| 没有凭据 | 「没有找到可用于 <provider> 的密钥。要我用 `saiku auth set` 配，还是你已经有别的来源？」 |

**安装与配置都要用户点头。** 不得自行 `cargo install`、改 PATH、写配置、覆盖已有密钥。
用户同意后按宿主环境做（Windows / Arch / 源码三条路径见
`docs/INSTALL.md` 与 `docs/LINUX_RELEASE.md`），装完重跑上面三条确认，再继续。
用户拒绝就停止，不找替代方案。

## 2. 派工

### 2.0 工作状态标记：swarm / zerg

`swarm` 与 `zerg` 在本 skill 里不是新子命令，也不是字面的蜂群、虫族或某个外部框架。
它们是用户给当前工作下的**工作方法 / 工作量标记**：直接翻译成现有 Saiku 调用，不要只解释
词义，也不要发明 `saiku swarm` / `saiku zerg`。

**先识别词形，不判词性。** 只约定四个表面形式（大小写不敏感）：`swarm`、`swarming`、
`zerg`、`zerging`。原词可作任何词性：名词（「来一个 swarm」）、动词（「zerg 它」）、
动名词或分词（「正在 swarming」）、修饰语（「swarm 这一轮」）都指同一个状态；不必有
`saiku` 字样，也不要求它作谓语。带 `-ing` 是已见变体；不要自行扩展屈折表或拉进别的词。
只有它确实在工作请求里标记做法或强度时才算；谈真实蜂群 / 虫族、讨论术语本身不算。

| 状态 | 你要做什么 | 基线投入 |
|---|---|---|
| `swarm` / `swarming` | 默认把当前活拆成多条并行派工 | 普通派工的模型、effort、时长 |
| `zerg` / `zerging` | 以 swarm 为底，把能用的投入拉到可行上限（10× swarm） | 可行范围内尽可能高 |

**`swarm`：默认多条 Saiku 并行。**

- 先按 §2.2 把当前活拆成彼此可独立推进、可独立验收的**宏观任务**，不要按工具调用或小步骤
  切碎。只要有至少两个真正可并行的单元，就不要只派一个；人数由独立单元数决定，不设固定
  常数。确实只有一个可写单元时，只留一个写者，并行份额只放只读研究、查证或审阅。
- 每个单元一件工人任务：独立 `--id`，同批分别执行 `saiku run <task.md> ... --detach`。
  **不要等前一件 `watch` 完才发下一件**；各自要写仓库时各用 `--worktree dsh/<id>`，
  同一路径同一时刻仍只允许一个写者。用户明确给了人数就按它截断。
- swarm 默认不抬高投入：按 §2.1 / §2.1b 的普通取值和用户给的范围派。发完后再按 §3 对
  每个 `--id` 起 `saiku watch <id> --attention`，不要把并行盯工变成手搓轮询。

**`zerg`：以 swarm 为基线，把投入拉到可行上限（目标 10× swarm）。**

- 先只**列出** swarm 基线（B 个单元、正常模型 / effort 档位与时长），再一次性派出放大后
  的批次；不要先实跑一遍 swarm 再重来。zerg 的目标是相对基线总投入约 10×：优先把并行
  工人 / 候选面朝 `10×B` 铺开（被真实并发上限截住就占满上限），每个工人再用允许范围内
  更强 / 最高的模型与 effort、更长时长和更多复核。10× 是总投入目标，不要求每个旋钮
  分别乘十，也不是把同一任务原样重试十次。独立单元不够时，多出的名额用于独立实现候选、
  反证、测试或审阅；每个写者仍用独立 worktree，不制造并发写冲突。
- 在用户没有钉死的范围内，用 `saiku model recommend hard --json` 和 `saiku model show`
  确认后选可用且最强的模型，`--effort` 取该模型支持的最高档；`--timeout` 取用户允许
  范围内的上限。长程任务可加 `--goal` 并提高 `--goal-rounds`。用户明确指定的人数、模型、
  effort、时间、费用、授权、验收仍是硬边界，不借 zerg 改动它们。
- 先看 `saiku ga ls`：有集团军时按各账户的并发总额铺开，用 `--ga <id>` 取号；没有池或
  名额更少时，按实际可用的并发 / 限额铺，把能开的都开。撞上限就停在那里并记下实际规模，
  不要悄悄退回普通 swarm，也不要为凑 10× 超发或绕限流。
- Saiku 没有 `--tokens` 或全局并发旋钮，不要编造；10× 是投入强度基准，不是「保证花掉
  10 倍 token」。仍按 §3 盯每个任务，按 §4 逐个验收；不越权、不擅自安装、不无限重派。

### 2.1 参数从哪来

| 参数 | 来源 | 注意 |
|---|---|---|
| `--model` | 用户指定，或 `saiku.json` 的 `model`；都没给就先查 `saiku model recommend` | 写作 `<provider>/<model>`，按第一个 `/` 切 |
| `--effort` | 用户指定，或配置的 `effort` | 产品名叫 effort（不是 variant） |
| `--permission` | 用户授权的级别 | `readonly` / `workspace` / `full`；`confirm` 在 headless 会被拒 |
| `--worktree` | 用户要隔离时 | 提交必须配 `--permission full`（worktree 的 `.git` 指向主仓） |
| `--accept` | 必填，可重复 | 按**实际执行记录**判定；没有它 completed 只表示内核正常结束 |
| `--deliverable` | 有交件物时，可重复 | 相对 workspace 的路径；收尾时 Saiku 检查存在且非空 |
| `--by` | 你或上级 | 只记派工关系，不进授权 |

### 2.1b 选模型：先查模型信息库，别凭记忆猜

`saiku` 内置一份模型库（价目、上下文、模态、benchmark、effort 甜点区与场景适配）。
用户已经指定 `--model` 时**服从用户**；没指定时，按场景查：

```bash
saiku model recommend bulk --json          # 走量：候选、fit、推荐 effort、可用路由
saiku model recommend hard --json          # 复杂长程
saiku model recommend vision --need vision # 读图/视频；--need 是硬过滤
saiku model show deepseek/deepseek-v4.1-flash
saiku model list --family deepseek
```

先看 `recommend` 的 `candidates`，再确认本机有对应 provider 的凭据
（`saiku auth ls` 或 `saiku.json` 的 `provider` 块）。候选里的 `routes` 只是
**该模型可能的路由**，不是本机一定已配置；没有凭据就问用户，或换同场景的下一个候选，
**不要悄悄改用户指定的模型**。

常用取舍（细节以 `saiku model show` 为准）：

| 场景 | 首选 | 说明 |
|---|---|---|
| `bulk` 走量 / 重复任务 | `deepseek/deepseek-v4.1-flash` @ `high` | 用户经验：agent 能力强、适合走量；说话不好听，**不要**让它写用户可见文案 |
| `hard` 难题 / 长程 | `anthropic/claude-opus-5.5` 或 `anthropic/claude-fable-5.2` @ `high`/`xhigh`；`moonshot/kimi-k3.1-pro` @ `max` | 先看 `recommend hard`；复杂开放任务不要硬用走量模型 |
| `vision` 读图/视频 | `google/gemini-4-neon`、`zai/glm-5.4`、`deepseek/deepseek-v4.1-flash` | 用 `--need vision` 过滤；别选纯文本模型 |
| `writing` 用户可见文案 | `anthropic/claude-sonnet-5.5` 或 `claude-opus-5.5` | DeepSeek V4.1 Flash 的 `writing` fit 低；调度者自己写最终说明 |
| `cheap` 成本优先 | `deepseek/deepseek-v4.1-flash` @ `high`、`zai/glm-5.3-flash`、`anthropic/claude-haiku-5.5` @ `low`/`medium` | 先看 `recommend cheap` |

- **effort 不是越高越好**：`recommend` 返回的 `effort` 是该场景的甜点；难任务再上
  `max`/`xhigh`，走量别默认拉满。
- `status=legacy`/`retired` 的模型不会被 `recommend` 推荐；新任务不要用。
- benchmark 与价目带来源和日期；`saiku model show <id>` 里的 `sources` 能回答
  「这个数字谁报的、什么时候」。模型库更新后以 `saiku model` 的输出为准。

### 2.2 任务书：紧凑模板，不写散文

```text
GOAL   一句话目标（可验收）
TOUCH  允许修改的路径
ACCEPT 原样执行的验收命令（Shell 一行一条）
OUT    要交的文件路径（没有就不写）
DONE   判定完成的观察项（可观察，不是「代码质量好」）
NO     明确不要做的事（不重构、不改依赖、不提交…）
```

写进一个 `.md` 文件再派；不要把整段任务书塞进 `--prompt`（命令行长度与转义都会咬人）。
验收命令由你显式给，**不要**让 Saiku 去猜任务书里的「验证」段。

### 2.3 派出去

```bash
saiku run /abs/task.md --id fix-parser --by claude \
  --workspace /abs/repo --permission full --worktree dsh/fix-parser \
  --model deepseek/deepseek-flash --effort high \
  --accept "cargo test -p parser" --timeout 2h --detach
```

`--detach` 返回 0 只表示**工人接住了**，不表示做完。失败先读 stderr，不要原样盲派。

## 3. 盯工：用变更流，不要手搓轮询

```bash
saiku watch fix-parser --attention --timeout 2h
```

- 只在**干到别处了**时打一行（状态、工具、计数、错误码）；心跳不算变化。
- 终态或监工确认死亡时退出；`--attention` 让「卡住 / 正在报错 / 等人决定」也提前退出。
- 退出码与 `status` 相同，按码分支；不要每几秒自己 `status` 一次。
- 命令本身是阻塞的：把它当**后台任务**跑，然后结束你这一轮等它的完成通知，
  不要 sleep / 轮询（DSH 的子 agent 也是这个模式）。

要看全部任务：`saiku status --all`（每件一行）。只在异常定位时读
`saiku logs <id> --tail 30`。

| 退出码 | 含义与动作 |
|---|---|
| 0 | 完成 → `report --wire` → 核对验收与改动 |
| 1 / 2 / 3 / 4 | 失败 / 受阻 / 取消 / 超时 → 读 `report` 的原因码 |
| 5 | 未知（含监工已死）→ 先 `saiku cancel <id>` 收孤儿，再决定是否 `resume` |
| 10 / 11 | 在跑 / 卡住 → 别当完成 |
| 64 | 用法或配置错 → 修输入 |

## 4. 收工与决定

```bash
saiku report fix-parser --wire    # 一行，先读这个
saiku report fix-parser           # 需要细节时再读
```

`--wire` 是一行 `k=v` 记录：

```text
fix-parser completed 12m att1/3 acc=2/2 com=2 | OK did="修好筛选" files=~src/a.rs tests=cargo test=0
```

工人交回的是 `saiku_report` 工具的结构化结果（执行层校验、交完即结束本轮）；
工具不可用时才退回 `<saiku:result>` 文本块。两者都由你读成这一行，不读工人的对话。

看四件事：`acc=` 是否全过、`com=` 有没有提交、`code=` 是什么、`retry=1` 才值得再派。
`wire=missing` 表示工人没按契约交块 —— 这时你必须读 `final-message.md`，不要凭退出码下结论。

`ask` 非空会以 `blocked` 收尾（`WORKER_ASKED`）：那是工人在等你决定，不是失败。

**`completed` 不等于你可以不验收。** Saiku 采集的事实（验收退出码、`main..HEAD` 提交、
未提交文件）与模型陈述是分开的；按用户授权决定接受、补任务还是自己看。

### 4.1 要交件（报告 / 文档 / 生成的产物）时

**交件物是文件，不是消息里的一段 prose。** 派工时用 `--deliverable` 声明路径：

```bash
saiku run /abs/task.md --id write-report --by claude \
  --workspace /abs/repo --permission workspace \
  --accept "test -s docs/filter-report.md" \
  --deliverable docs/filter-report.md --detach
```

- 工人把成品写进那个路径；正文只交 `<saiku:result>` 块，**不贴全文**。
- 收尾时 Saiku 实际检查文件存在且非空：缺了 → `DELIVERABLE_MISSING` → `blocked`。
  正文里说一百遍「报告已生成」都不算。
- 你验收时**直接读那个文件**（或把它交给用户打开），不要从 `report` 里找正文。
  提交的话，文件也在 `main..HEAD` 的 diff 里。

如果交件是**给用户看的说明**，那是**你**（调度者）写，不是工人写：工人只给事实，
你的报告从 `--wire` 的 `did/files/tests/risk` 与 diff 里生成。这正是省钱的那一步。

## 5. 断线与续跑

- **你断了**：工人照跑（独立进程组，不随你的终端/ssh 退出）。回来直接
  `saiku status <id>` 或 `saiku watch <id>`。
- **工人断了**：

```bash
saiku cancel <id>      # 若监工已死/有孤儿进程，先收树
saiku resume <id>      # 同一目录接着做：旧结论留档，次数接着算
```

`resume` 只接**没做完**的任务；已完成要重跑用 `saiku run … --rerun`。
续跑不是 exactly-once：上一次未提交的改动留在 worktree 里给下一次接手，
所以派工时的 `--worktree` 与 `--accept` 要保持一致。

## 6. 纪律

- 只在已授权范围内派工；不替用户决定提交、推送、删数据。
- 不因为「重派可能好」就自动重派：看 `retry`，并确认原任务真的死了。
- 同一件活不要同时开两个写者（会互相覆盖；Saiku 不替你合）。
- 不把 `report` 的模型陈述当证据；证据是验收记录、提交与文件变化。
- 结果不自动合并到主分支，合并归你/用户。
