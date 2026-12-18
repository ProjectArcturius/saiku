# Saiku 模型信息库

`catalog.json` 是**事实 + 经验 + 派工建议**三合一的数据文件，编进 `saiku` 二进制
（`saiku-core::models::ModelCatalog::builtin`）。调度者用：

```bash
saiku model list
saiku model show deepseek/deepseek-v4.1-flash
saiku model recommend bulk --json
saiku model recommend vision --need vision
saiku model scenarios
```

临时改一份库（不重编二进制）：

```bash
saiku model recommend hard --models .\my-models.json
# 或
$env:SAIKU_MODELS = 'D:\models\catalog.json'
```

## 为什么要这个库

派工时**按场景选模型**，而不是把上次用顺手的那条路由复用到所有任务。模型之间
不是「强弱排序」：DeepSeek V4.1 Flash 便宜、agent 能力强但说话不好听；Claude
Opus 5.5 做复杂长程更稳但贵；Gemini 4 Hydrogen 的定位是高并发执行；GLM-5.4
原生视频/图像输入。把「哪类任务用什么、开哪档 effort」写进数据，skill 才能
一致地告诉调度者，而不是每个 agent 各自猜。

## 三层数据（别混）

| 层 | 字段 | 含义 |
|---|---|---|
| 事实 | `context_window` / `max_output` / `modalities` / `pricing` / `benchmarks` | 厂商或第三方公开数据；每条带 `source`、`as_of`/`date` |
| 经验 | `style`、`sources[kind=user-experience]`、`dispatch.notes` | 用户或团队的体感；**不作为 benchmark 引用** |
| 决策 | `efforts.by_scenario`、`dispatch.fit`、`efforts.sweet_spot` | Saiku 的派工建议，不是厂商结论 |

`benchmark` 必须写 `harness`（有的话）——不同 harness 的 SWE 分数不可横比。
`dispatch.fit.score` 只允许 1–5，只用于**同一场景内排序**，不要拿它做跨场景总榜。

## 字段速查

- `id`：规范 id，`<family>/<model>`；`show` / `recommend` 用它。
- `aliases`：常见写法（官方模型名、带点/不带点的 id）。
- `status`：`current` / `preview` / `legacy` / `retired`。`recommend` 只推荐前两种。
- `modalities.input`：`text` / `image` / `video` / `audio`。`supports_vision()` 看
  `image` 或 `video`；`--need vision` 据此过滤。
- `efforts`：
  - `supported` / `default` / `sweet_spot`：模型支持哪些档、默认哪档、综合建议哪档。
  - `by_effort`：逐档写「适合什么 / 别用来做什么」。
  - `by_scenario`：**同一模型在不同场景下推荐不同 effort** 就写这里。
  - 没有可调 effort 的模型（例如 Kimi K2.7 Code）让 `supported` 为空、省略
    `default`/`sweet_spot`。
- `pricing[]`：`provider` / `currency` / `input` / `cached_input` / `output`（每 1M token）。
  同一模型可以有多条（峰谷价、导入期价）。
- `benchmarks[]`：`name` / `score` / `unit` / `harness` / `date` / `source`。
- `routes[]`：`<provider>/<model>` 的可能路由；**本机能不能用取决于 `saiku.json`
  的 provider 块与 `saiku auth ls`**，库不替你配密钥。
- `dispatch.fit.<场景>`：`score`（1–5）+ `effort`（建议档）+ `note`。
- `sources[]`：`kind` 用 `official` / `third-party` / `user-experience`；用户经验
  单独一类，别以后当成实测。

## 更新纪律

1. 改完先跑 `cargo test -p saiku-core models --offline`（校验 JSON、effort 档、
   场景键与 id 唯一性）。
2. 新增场景：先在顶层 `scenarios` 登记；`dispatch.fit` / `by_scenario` 的键必须
   已登记，否则加载会报错。
3. 价目/benchmark 至少保留 `as_of`/`date` 与 `source`。找不到可信来源就空着，
   不要编数字；写在 `style` 或 `dispatch.notes` 里并标 `user-experience`。
4. `legacy` 不要删：保留历史对照，但 `recommend` 会跳过它。
5. 模型库是快照，不是自动抓取。超过一个版本没更新时，先 `show` 看日期，再决定
   要不要用；不要凭旧库给用户下「现在最便宜/最强」的断言。

## 本轮覆盖（2026-12-18）

DeepSeek、Gemini、Claude、GLM、Kimi 五个系列共 17 个模型条目。DeepSeek V4.1 Flash
的用户经验（「说话不好听但 agent 能力强，适合走量，开 high effort」）同时落在
`style`、`dispatch.fit.bulk`、`efforts.by_scenario.bulk` 与一条
`user-experience` source 里，四处的口径一致。
