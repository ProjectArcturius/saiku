---
name: saiku-dispatch
description: Dispatch coding work to Saiku worker agents and follow it to a decision. Load only when the user explicitly asks to use Saiku, to dispatch/delegate to workers, or for multi-agent work; never installs anything without the user's approval.
---

# Saiku 派工

Saiku 是**派工器**：你（调度者）把任务派给工人 Agent，工人干活、少说话、
只交结构化的结论与证据；你按一行状态与一行回报决定「接受 / 重派 / 自己看」。

## 0. 什么时候才用

只有用户**明确提出**下面任一意思时才执行本 skill 的主内容：

- 「用 saiku」「让 saiku 去派」「派个工人」「让工人做」；
- 「多 agent 协作」「并行做这几件事」「派出去做」；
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

### 2.1 参数从哪来

| 参数 | 来源 | 注意 |
|---|---|---|
| `--model` | 用户指定，或 `saiku.json` 的 `model` | 写作 `<provider>/<model>`，按第一个 `/` 切 |
| `--effort` | 用户指定，或配置的 `effort` | 产品名叫 effort（不是 variant） |
| `--permission` | 用户授权的级别 | `readonly` / `workspace` / `full`；`confirm` 在 headless 会被拒 |
| `--worktree` | 用户要隔离时 | 提交必须配 `--permission full`（worktree 的 `.git` 指向主仓） |
| `--accept` | 必填，可重复 | 按**实际执行记录**判定；没有它 completed 只表示内核正常结束 |
| `--deliverable` | 有交件物时，可重复 | 相对 workspace 的路径；收尾时 Saiku 检查存在且非空 |
| `--by` | 你或上级 | 只记派工关系，不进授权 |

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
  --model opencode-go/deepseek-v4.1-flash --effort high \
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
