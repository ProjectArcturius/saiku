//! worker 主流程。
//!
//! 顺序固定为：校验（任务书 / 配置 / Agent / 授权）→ 拉起运行时 → 握手 →
//! 提交 → 消费事件直到 terminal → 收尾 → 出结论。
//!
//! 这里最重要的三个判断，都写在代码注释里：
//!
//! 1. **`session/prompt` 的回执只表示入队**，不代表模型回答完了。完成判定必须
//!    依赖「观察到 `turn/end`」加上「`session/wait` 确认空闲」两件事。
//! 2. **缺失 terminal 一律按 `unknown`**。进程提前退出、只空闲不出 terminal，
//!    都不能算成功 —— 那正是「看起来跑完了」最危险的一种。
//! 3. **验收证据取自工具执行记录**，不由 worker 自己再跑一遍命令。
//!    自己跑会绕过授权（验收身份不是提权理由），也拿不到模型实际的执行上下文。

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use saiku_core::agent::{AgentRegistry, SystemPrompt};
use saiku_core::authz::{ExecutionPlan, Permission};
use saiku_core::config::{RuntimeSpec, WorkerConfig};
use saiku_core::error::{code, SpecError};
use saiku_core::event::WorkerState;
use saiku_core::mode::AgentId;
use saiku_core::result::{
    TaskResult, TaskStatus, VerificationKind, VerificationOutcome, VerificationRecord,
};
use saiku_core::task::{Acceptance, TaskSpec};
use saiku_core::EXIT_SPEC_ERROR;
use saiku_dsh::process::RuntimeProcess;
use saiku_dsh::projection::Projection;
use saiku_dsh::protocol::{self, method, InitializeParams, SessionEventParams, SessionPromptParams};
use saiku_dsh::transport::{self, DshError, Inbound, Transport};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::ChildStderr;
use tokio::sync::{mpsc, Mutex};

use crate::args::{TaskSource, WorkerArgs};
use crate::cancel::{CancelSignal, CancelWatcher};
use crate::report::{write_result_file, EventSink, WriteOutcome};
use crate::status::{self, StatusFile, StatusWriter};

/// 取消文件的轮询间隔。
const CANCEL_POLL: Duration = Duration::from_millis(100);
/// 等到空闲但还没见到 terminal 时，再给 terminal 留的宽限。
const TERMINAL_GRACE: Duration = Duration::from_secs(3);
/// 收尾时等待进程退出的上限。
const TERMINATE_GRACE: Duration = Duration::from_secs(10);

/// 一个已占住的名额：刷心跳直到进程结束，退出时把租约目录删掉。
///
/// 释放放在 Drop 里而不是收尾路径上：收尾有过很多条（成功、失败、取消、超时、
/// 进程被强杀之外的所有情况），漏一条就永久少一个名额。
struct LeaseGuard {
    dir: PathBuf,
}

impl LeaseGuard {
    fn hold(dir: PathBuf) -> Self {
        let beat = dir.clone();
        let _ = std::fs::create_dir_all(&beat);
        std::thread::spawn(move || loop {
            let _ = std::fs::write(beat.join("beat"), crate::status::now_ms().to_string());
            std::thread::sleep(Duration::from_secs(25));
        });
        Self { dir }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 通过校验、可以执行的任务。
struct Prepared {
    config: WorkerConfig,
    plan: ExecutionPlan,
    system_prompt: SystemPrompt,
    /// 已经解析好的运行时启动参数（第一条是主路由，其余是 fallback）。
    ///
    /// 在 `prepare` 阶段就解析完，是为了让「运行时不可用」这类拒绝发生在
    /// **建立任何状态之前** —— 否则主控会先在 stdout 上看到半条事件流、
    /// 然后才收到退出码 64，那种顺序很难解释。
    commands: Vec<RuntimeCommand>,
    /// 第一次 attempt 的编号。普通派工是 1；`saiku resume` 把它接到上一次后面。
    attempt_base: u32,
    run_dir: PathBuf,
    cancel_file: Option<PathBuf>,
    result_path: Option<PathBuf>,
    task_label: String,
    /// 派工关系的边与节点标签：只在 `status.json` 里落一次，不改任何判定。
    assigned_by: Option<String>,
    title: Option<String>,
    /// stdout 的呈现方式：工人模式是 JSONL，一般模式给人看的文本。
    format: crate::report::SinkFormat,
    /// 执行层表达不了、只留档的授权缺口（来自 [`RuntimeCommand::guard_notes`]）。
    guard_notes: Vec<String>,
}

/// 运行时的启动参数。
struct RuntimeCommand {
    program: PathBuf,
    args: Vec<String>,
    /// 含密钥（真实 DSH）。只在内存里，从不落盘。
    env: BTreeMap<String, String>,
    inherit_env: bool,
    /// 状态目录建好之后才写的文件（DSH patch）。
    pending_files: Vec<(PathBuf, String)>,
    /// 这条路由交给 `initialize` 的 provider / model / effort 与展示名。
    ///
    /// 放在命令上而不是从配置里读：fallback 时每条路由各有自己的模型，
    /// 而 `initialize` 一旦握手就钉住了 —— 换路由只能开新 attempt。
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
    label: String,
    /// 执行层表达不了、只留档的授权缺口（目前是 commit / push）。
    ///
    /// 带着它一路走到结论：写进 `result.unverified` 与事件流。缺口**写在纸上**才算
    /// 如实，藏在内存里就等于没有。
    guard_notes: Vec<String>,
}

/// 入口：返回进程退出码。
pub async fn run(args: WorkerArgs) -> i32 {
    let prepared = match prepare(&args) {
        Ok(prepared) => prepared,
        Err(error) => {
            emit_spec_error(&error);
            return EXIT_SPEC_ERROR;
        }
    };
    execute(prepared).await
}

fn prepare(args: &WorkerArgs) -> Result<Prepared, SpecError> {
    // 先解析呈现方式：参数错了要在动任何状态之前拒绝。
    let format = crate::report::SinkFormat::parse(&args.format).ok_or_else(|| {
        SpecError::new(
            code::CONFIG_INVALID,
            format!("--format 只支持 jsonl 与 text，得到 `{}`", args.format),
        )
    })?;
    let config = WorkerConfig::load(&args.config)?;
    let (task, task_label) = load_task(&args.task)?;

    let registry = AgentRegistry::load(&config.agents.dir, &config.agents.prompts_dir)?;
    let agent = match &task.agent {
        Some(raw) => AgentId::parse(raw)?,
        None => AgentId::Echo,
    };
    // Agent 定义里的 permission_profile 是第三层上限：只读角色不会因为
    // 启动配置宽松就拿到写权限。
    let ceiling = registry.definition(agent)?.permission_profile;
    let plan = ExecutionPlan::resolve_with_ceiling(&config, &task, Some(ceiling))?;
    // 派工关系与标题在**任何状态建立之前**取好；它们不进授权、不进 prompt。
    let assigned_by = task.assigned_by.clone();
    let title = status::derive_title(&task.instruction);
    // 工作区指令由 DSH 的既有机制装载（PRODUCT_PLAN §5.3），M1 不重复注入。
    let system_prompt =
        registry.compose_system_prompt(config.prompt_scope, plan.policy.agent, plan.policy.mode, None)?;

    let run_dir = config.state_root.join("runs").join(&plan.task_id);
    // 运行时能力在建立任何状态之前就查清（主路由与全部 fallback）。
    let commands = runtime_commands(&config, &plan, &system_prompt, &run_dir)?;
    // 缺口说明要跟着结论走（`commands` 之后会被移进 `Prepared`）。
    let guard_notes = commands.first().map(|c| c.guard_notes.clone()).unwrap_or_default();

    let watcher = CancelWatcher::new(args.cancel_file.clone(), &plan.task_id);
    watcher.preflight()?;

    let settled = run_dir.join("result.json");
    if settled.is_file() {
        return Err(SpecError::new(
            code::TASK_ALREADY_SEEN,
            format!(
                "状态目录里已经有 task_id `{}` 的结论：{}。要接着做用 `saiku resume {}`，要重跑加 --rerun",
                plan.task_id,
                settled.display(),
                plan.task_id
            ),
        ));
    }
    std::fs::create_dir_all(&run_dir).map_err(|e| {
        SpecError::new(code::CONFIG_INVALID, format!("状态目录不可写：{} —— {e}", run_dir.display()))
    })?;
    std::fs::write(run_dir.join("system-prompt.md"), system_prompt.text()).map_err(|e| {
        SpecError::new(code::CONFIG_INVALID, format!("写入 system-prompt.md 失败：{e}"))
    })?;
    for (path, text) in commands.iter().flat_map(|c| c.pending_files.iter()) {
        std::fs::write(path, text).map_err(|e| {
            SpecError::new(code::CONFIG_INVALID, format!("写入 {} 失败：{e}", path.display()))
        })?;
    }

    Ok(Prepared {
        config,
        plan,
        system_prompt,
        commands,
        attempt_base: args.attempt_base.max(1),
        run_dir,
        cancel_file: args.cancel_file.clone(),
        result_path: args.result.clone(),
        task_label,
        assigned_by,
        title,
        format,
        guard_notes,
    })
}

fn load_task(source: &TaskSource) -> Result<(TaskSpec, String), SpecError> {
    match source {
        TaskSource::File(path) => Ok((TaskSpec::load(path)?, path.display().to_string())),
        TaskSource::Stdin => {
            let mut raw = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw)
                .map_err(|e| SpecError::task_unreadable("<stdin>", e))?;
            let cwd = std::env::current_dir().map_err(|e| {
                SpecError::new(code::TASK_INVALID, format!("取当前目录失败：{e}"))
            })?;
            Ok((TaskSpec::parse(&raw, &cwd)?, "<stdin>".to_string()))
        }
    }
}

fn runtime_commands(
    config: &WorkerConfig,
    plan: &ExecutionPlan,
    system_prompt: &SystemPrompt,
    run_dir: &Path,
) -> Result<Vec<RuntimeCommand>, SpecError> {
    match &config.runtime {
        RuntimeSpec::DshSdk {
            node,
            entry,
            profile,
            route,
            route_fallbacks,
            sandbox,
            session_log_upload,
            preamble,
            ..
        } => {
            // 先查入口，再查路由：运行时没装是更早、更确定的一层原因
            // （`a_missing_dsh_runtime_is_refused_before_any_state_is_created` 断言的就是它）。
            if !entry.is_file() {
                return Err(SpecError::new(
                    code::RUNTIME_ENTRY_MISSING,
                    format!("DSH 入口不存在：{}。先运行 `saiku runtime install`", entry.display()),
                ));
            }
            let primary = route.as_ref().ok_or_else(|| {
                SpecError::new(code::CONFIG_INVALID, "runtime.dsh-sdk 缺 route：不知道该往 patch 里写哪个适配器")
            })?;
            let mut routes = vec![primary.clone()];
            routes.extend(route_fallbacks.iter().cloned());
            // 路由（给 patch）与模型（给 initialize）按位对应。手工写的启动配置
            // 也可能直接给这两份清单，所以这里显式查长度而不是默默截断。
            let models: Vec<saiku_core::config::ModelRoute> = config
                .model
                .iter()
                .cloned()
                .chain(config.model_fallbacks.iter().cloned())
                .collect();
            if routes.len() != models.len() {
                return Err(SpecError::new(
                    code::CONFIG_INVALID,
                    format!(
                        "路由与模型数量不一致：route 有 {} 条，model 有 {} 条（fallback 必须成对）",
                        routes.len(),
                        models.len()
                    ),
                ));
            }
            let mut out = Vec::with_capacity(routes.len());
            for (index, (route, model)) in routes.iter().zip(models.iter()).enumerate() {
                out.push(dsh_runtime_command(DshCommandInput {
                    config,
                    plan,
                    node,
                    entry,
                    profile,
                    route,
                    provider: model.provider.clone(),
                    model: model.model.clone(),
                    reasoning_effort: model.reasoning_effort.clone(),
                    sandbox,
                    session_log_upload: *session_log_upload,
                    preamble: preamble.as_deref(),
                    system_prompt,
                    run_dir,
                    index,
                })?);
            }
            Ok(out)
        }
        RuntimeSpec::FixtureSdk { entry, scenario } => {
            Ok(vec![fixture_runtime_command(entry, scenario, &config.env, plan)?])
        }
    }
}

struct DshCommandInput<'a> {
    config: &'a WorkerConfig,
    /// 已经算好的执行计划：patch 里的限制行由它的 `policy` 投影而来。
    plan: &'a ExecutionPlan,
    node: &'a Path,
    entry: &'a Path,
    profile: &'a str,
    route: &'a saiku_core::config::RouteSpec,
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
    sandbox: &'a str,
    session_log_upload: bool,
    preamble: Option<&'a Path>,
    system_prompt: &'a SystemPrompt,
    run_dir: &'a Path,
    /// 第几条路由：patch 文件名靠它区分，否则 fallback 会覆盖主路由的 patch。
    index: usize,
}

/// 真实 DSH（PRODUCT_PLAN §9.2a）：`node <bin.js> --profile sdk --patch <run_dir>/dsh-patch.json`，
/// `DSH_HOME` 是本任务独占的 `<run_dir>/dsh-home` —— 不碰 Desktop 的真实 home（参 AGENTS.md P15）。
fn dsh_runtime_command(input: DshCommandInput<'_>) -> Result<RuntimeCommand, SpecError> {
    if !input.entry.is_file() {
        return Err(SpecError::new(
            code::RUNTIME_ENTRY_MISSING,
            format!(
                "DSH 入口不存在：{}。先运行 `saiku runtime install`",
                input.entry.display()
            ),
        ));
    }
    let route = input.route;
    // 密钥在这里取，取不到就以 64 退出 —— 不要等到模型请求时才发现。
    let key = saiku_core::provider::read_key_from_spec(route, &saiku_core::userconfig::auth_path())?;

    // 执行层限制：启动档位（配置里那一行）与最终策略取交集，只能更严。
    // 放在这里而不是渲染 patch 的那一侧，是因为**表达不了的项要在这里就拒**：
    // 主控看到的是退出码 64 加一条说清缺什么的错误，而不是一个跑到一半才发现越权的任务。
    let startup = Permission::from_sandbox(input.sandbox)?;
    let guard = input.plan.policy.execution_guard(startup)?;
    for note in &guard.recorded {
        eprintln!("saiku: 授权缺口（已留档，执行层不拦）—— {note}");
    }

    let mut persona = input.system_prompt.text();
    if let Some(path) = input.preamble {
        let text = std::fs::read_to_string(path).map_err(|e| {
            SpecError::new(code::CONFIG_INVALID, format!("读工人守则 {} 失败：{e}", path.display()))
        })?;
        persona.push_str("

---

");
        persona.push_str(&text);
    }
    let patch_name = if input.index == 0 {
        "dsh-patch.json".to_string()
    } else {
        format!("dsh-patch-{}.json", input.index)
    };
    let patch_path = input.run_dir.join(patch_name);
    let patch = saiku_dsh::runtime::render_patch(&saiku_dsh::runtime::PatchInput {
        route,
        persona_suffix: &persona,
        session_log_upload: input.session_log_upload,
        session_search: false,
        // headless 永远没人回答 ask_user；0.2.2 起这一行才存在，低版本写了会报 not found。
        // headless 没有人能回答提问：`ask_user` 必须摘掉，否则整次运行会干等到超时。
        // 这一条**与版本无关**（0.2.1 就已经有该工具，参 docs/FRONTEND_MATRIX.md F5）。
        blocking_tools: true,
        guard: &guard,
        tool_report: true,
    });
    // 插件与 patch 同目录：patch 行里的 `./saiku-report.mjs` 由 loader 相对它锚定。
    let plugin_path = input.run_dir.join("saiku-report.mjs");
    let plugin_source = include_str!("../../../runtime/saiku-report.mjs").to_string();

    let mut env = input.config.env.clone();
    // 环境变量里给的也是**交集之后**的档：base bundle 的默认值只看启动配置，我们不吃它。
    for (k, v) in saiku_dsh::runtime::runtime_env(&input.run_dir.join("dsh-home"), guard.sandbox) {
        env.insert(k, v);
    }
    env.insert(route.key_env.clone(), key);
    // 插件把结果写到这里；监工收尾时读它（`conclude` 里优先于正文里的文本块）。
    env.insert(
        "SAIKU_REPORT_PATH".to_string(),
        input.run_dir.join("wire.json").display().to_string(),
    );

    Ok(RuntimeCommand {
        program: input.node.to_path_buf(),
        args: vec![
            input.entry.display().to_string(),
            "--profile".into(),
            input.profile.to_string(),
            "--patch".into(),
            patch_path.display().to_string(),
        ],
        env,
        inherit_env: true,
        pending_files: vec![(patch_path, patch), (plugin_path, plugin_source)],
        label: format!("{}/{}", input.provider, input.model),
        provider: input.provider,
        model: input.model,
        reasoning_effort: input.reasoning_effort,
        guard_notes: guard.recorded,
    })
}

/// 假 SDK 对端的启动参数。
///
/// 分成两个实现是刻意的：默认构建里必须**编译不出**夹具，而不是带着一段
/// 只在运行时报错的死代码 —— 发布包不该有能力指向一个假对端。
#[cfg(feature = "test-runtime")]
fn fixture_runtime_command(
    entry: &Option<PathBuf>,
    scenario: &Option<String>,
    config_env: &BTreeMap<String, String>,
    plan: &ExecutionPlan,
) -> Result<RuntimeCommand, SpecError> {
    let program = match entry {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(|e| {
            SpecError::new(
                code::RUNTIME_ENTRY_MISSING,
                format!("取当前可执行文件失败，无法回落到「重新执行自身」：{e}"),
            )
        })?,
    };
    let scenario = scenario.clone().unwrap_or_else(|| "success".to_string());
    if saiku_dsh::fixture::Scenario::parse(&scenario).is_none() {
        return Err(SpecError::new(
            code::CONFIG_INVALID,
            format!(
                "未知夹具场景 `{scenario}`；可用：{}",
                saiku_dsh::fixture::Scenario::ALL.join(", ")
            ),
        ));
    }
    let mut env = config_env.clone();
    if let Some(command) = first_command(plan) {
        env.insert(
            saiku_dsh::fixture::FIXTURE_COMMAND_ENV.to_string(),
            command,
        );
    }
    Ok(RuntimeCommand {
        program,
        args: vec!["__fixture-sdk".to_string(), "--scenario".to_string(), scenario],
        env,
        inherit_env: false,
        pending_files: Vec::new(),
        label: "（假内核）".to_string(),
        provider: "fixture".to_string(),
        model: "fixture".to_string(),
        reasoning_effort: None,
        // 夹具不是真实执行层，没有 guard 可算；缺口清单也只对真实 DSH 有意义。
        guard_notes: Vec::new(),
    })
}

#[cfg(not(feature = "test-runtime"))]
fn fixture_runtime_command(
    entry: &Option<PathBuf>,
    scenario: &Option<String>,
    _config_env: &BTreeMap<String, String>,
    _plan: &ExecutionPlan,
) -> Result<RuntimeCommand, SpecError> {
    let _ = (entry, scenario);
    Err(SpecError::new(
        code::RUNTIME_NOT_SUPPORTED,
        "本构建没有启用 test-runtime feature，假 SDK 对端不可用；\
         离线验收请用 `cargo run -p saiku-cli --features test-runtime`",
    ))
}

#[cfg(feature = "test-runtime")]
fn first_command(plan: &ExecutionPlan) -> Option<String> {
    plan.acceptance.iter().find_map(|a| match a {
        Acceptance::Command { command, .. } => Some(command.clone()),
        Acceptance::Manual { .. } => None,
    })
}

async fn execute(prepared: Prepared) -> i32 {
    let task_id = prepared.plan.task_id.clone();
    let run_dir = prepared.run_dir.clone();
    let mut sink = EventSink::new(&task_id, Some(run_dir.join("events.jsonl")), prepared.format);
    let mut projection = Projection::new();
    let mut watcher = CancelWatcher::new(prepared.cancel_file.clone(), &task_id);
    let liveness = prepared.config.liveness.clone();
    let started = status::now_ms();
    let mut status = StatusWriter::new(
        &run_dir,
        StatusFile {
            schema_version: saiku_core::SCHEMA_VERSION,
            task_id: task_id.clone(),
            state: "accepted".into(),
            terminal: None,
            host: status::host_name(),
            pid: std::process::id(),
            // 记下**自己**的启动时刻：读者据此把「同一个进程」与「被复用的 pid」分开。
            pid_started_at: status::process_start_ms(std::process::id()),
            runtime_pid: None,
            workspace: prepared.plan.workspace.display().to_string(),
            model: prepared.commands.first().map(|c| c.label.clone()),
            ga: prepared.config.ga.clone(),
            account: prepared.config.account.clone(),
            goal: None,
            assigned_by: prepared.assigned_by.clone(),
            title: prepared.title.clone(),
            started_at: started,
            heartbeat_at: started,
            progress_at: started,
            activity: status::Activity { kind: "starting".into(), name: None, summary: None, since: started },
            notice: None,
            counters: Default::default(),
            attempt: prepared.attempt_base,
            max_attempts: liveness.max_attempts,
            last_error: None,
            usage: None,
            limits: status::Limits {
                heartbeat_s: liveness.heartbeat_seconds,
                model_idle_s: liveness.model_idle_seconds,
                tool_stall_s: liveness.tool_stall_seconds,
            },
        },
    );

    // 容量租约：心跳跟着监工活着，监工死了心跳就停 —— 取号那边按过期回收。
    // 释放用 Drop，任何提前返回（失败、取消、超时）都不会漏掉名额。
    let _lease = prepared.config.capacity_lease.clone().map(LeaseGuard::hold);

    let _ = sink.state(WorkerState::Accepted, "任务书与启动配置已通过校验");
    let _ = sink.diagnostic(
        "info",
        None,
        &format!(
            "任务书 {}；生效授权 agent={} mode={} profile={} shell={} write=[{}]",
            prepared.task_label,
            prepared.plan.policy.agent,
            prepared.plan.policy.mode,
            prepared.plan.policy.profile,
            prepared.plan.policy.shell,
            describe_paths(&prepared.plan.policy.write_paths)
        ),
    );
    // 执行层表达不了的授权项：**在开始跑之前就说出来**。
    // 留一条诊断事件而不是只写进 result：主控盯的是事件流的开头，缺口混在结论里
    // 就等于没人看见。
    for note in &prepared.guard_notes {
        let _ = sink.diagnostic("warn", Some("AUTH_GUARD_GAP"), note);
    }
    // 这一行是「Echo 真的进了 system prompt」的可核对证据：片段的来源路径写出来。
    for section in &prepared.system_prompt.sections {
        let _ = sink.diagnostic(
            "info",
            Some("PROMPT_SECTION"),
            &format!("system prompt 片段 `{}` ← {}", section.name, section.source),
        );
    }

    // 整个任务一个墙钟预算，续跑不重置它。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(prepared.plan.timeout_seconds);
    let mut attempt: u32 = prepared.attempt_base;
    // 第几条路由。只有**模型侧失败且可重试**时才前进 —— 卡死与 DSML 泄漏
    // 换路由没有意义（那不是路由的错），所以它们留在同一条上重跑。
    let mut route: usize = 0;
    let mut prompt = prepared.plan.instruction.clone();
    loop {
        let command = &prepared.commands[route];
        status.status.attempt = attempt;
        status.status.model = Some(command.label.clone());
        status.flush(true);
        let ended = run_attempt(
            &prepared,
            command,
            &mut sink,
            &mut projection,
            &mut watcher,
            &mut status,
            &prompt,
            attempt,
            deadline,
        )
        .await;
        let retry = match &ended {
            AttemptEnd::Ran { outcome: RunOutcome::Stalled(reason), .. } => {
                Some(Retry::Same("STALLED", reason.clone()))
            }
            AttemptEnd::Ran { outcome: RunOutcome::TurnEnded, .. } if tool_call_as_text(&projection) => {
                status.status.counters.tool_call_as_text += 1;
                Some(Retry::Same("TOOL_CALL_AS_TEXT", "模型把工具调用当成正文吐出后收工".to_string()))
            }
            // 模型侧失败只有**可重试**的那几类才换路由；额度用尽、密钥无效、路由名错
            // 换哪个供应商都一样，重派只是白烧配额（§6.5.6 的 retryable 表）。
            _ if route + 1 < prepared.commands.len() => model_fallback_reason(&ended, &projection)
                .map(|(code, reason)| Retry::NextRoute(code, reason)),
            _ => None,
        };
        match retry {
            Some(Retry::Same(code, reason)) if attempt < liveness.max_attempts => {
                status.error(code, &reason);
                let _ = sink.diagnostic(
                    "warn",
                    Some(code),
                    &format!("第 {attempt} 次运行：{reason}；开第 {} 次（共 {} 次）", attempt + 1, liveness.max_attempts),
                );
                attempt += 1;
                prompt = continuation_prompt(&prepared.plan.instruction, attempt, &reason);
                continue;
            }
            Some(Retry::NextRoute(code, reason)) if attempt < liveness.max_attempts => {
                status.error(code, &reason);
                route += 1;
                attempt += 1;
                let next = &prepared.commands[route];
                let _ = sink.diagnostic(
                    "warn",
                    Some("MODEL_FALLBACK"),
                    &format!(
                        "第 {} 次运行因 {code} 失败：{reason}；换到备用路由 {}（第 {attempt} 次运行）",
                        attempt - 1,
                        next.label
                    ),
                );
                status.status.notice = Some(status::Notice {
                    code: "MODEL_FALLBACK".into(),
                    message: status::clip(
                        &format!("{code}：换到 {} 重试", next.label),
                        200,
                    ),
                    retryable: true,
                    at: status::now_ms(),
                });
                prompt = continuation_prompt(&prepared.plan.instruction, attempt, &reason);
                continue;
            }
            Some(Retry::Same(code, reason)) | Some(Retry::NextRoute(code, reason)) => {
                status.error(code, &reason);
                return conclude(&prepared, sink, projection, status, ended, Some(code));
            }
            None => return conclude(&prepared, sink, projection, status, ended, None),
        }
    }
}

/// 续跑时加在指令后面的说明。它不改变验收，只告诉模型「先看已经做到哪了」。
fn continuation_prompt(original: &str, attempt: u32, reason: &str) -> String {
    format!(
        "{original}\n\n---\n\n# 续跑说明（第 {attempt} 次）\n\n上一次运行被终止：{reason}。\
         工作区里可能已有上一次的成果：先 `git status` 与 `git log --oneline -10` 看已完成的部分，\
         接着做剩下的，不要重做已提交的功能块。"
    )
}

/// 模型侧失败是否值得「换一条路由再试」。
///
/// 只认**可重试**的失败类（限流 / 5xx / 网络）：额度用尽、密钥无效、路由名错、
/// 上下文超限换供应商也一样，要由调度者改配置，而不是让工人白烧一次配额。
fn model_fallback_reason(ended: &AttemptEnd, projection: &Projection) -> Option<(&'static str, String)> {
    let AttemptEnd::Ran { .. } = ended else { return None };
    // 只有「轮次以 error 收尾」才算模型失败；`blocked` / `max-tokens` / 取消都不是。
    if projection.last_end().map(|e| e.kind.as_str()) != Some("error") {
        return None;
    }
    let text = projection
        .failures
        .iter()
        .map(|f| f.message.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let provider_code = projection
        .last_end()
        .and_then(|e| e.code.clone())
        .or_else(|| projection.failures.iter().rev().find_map(|f| f.code.clone()));
    let class = saiku_core::failure::classify_with(
        projection.last_end().and_then(|e| e.status),
        provider_code.as_deref(),
        &text,
    );
    if class.retryable {
        Some((class.code, text))
    } else {
        None
    }
}

/// 续跑时的两种重试：同一条路由重跑，或换下一条路由。
enum Retry {
    Same(&'static str, String),
    NextRoute(&'static str, String),
}

/// 一次运行（attempt）的结局。
enum AttemptEnd {
    /// 还没进入主循环就失败了：结果已经写好。
    Early { result: TaskResult, termination: ProcessTermination },
    Ran {
        outcome: RunOutcome,
        termination: ProcessTermination,
        runtime_version: Option<String>,
        session_id: String,
        wait_error: Option<String>,
    },
}

/// 拉起运行时 → 握手 → 提交 → 消费到终态 → 收尾。卡死时返回 `Stalled`，由调用方决定是否续跑。
#[allow(clippy::too_many_arguments)]
async fn run_attempt(
    prepared: &Prepared,
    command: &RuntimeCommand,
    sink: &mut EventSink,
    projection: &mut Projection,
    watcher: &mut CancelWatcher,
    status: &mut StatusWriter,
    prompt: &str,
    attempt: u32,
    deadline: tokio::time::Instant,
) -> AttemptEnd {
    let task_id = prepared.plan.task_id.clone();

    let _ = sink.state(WorkerState::Starting, &format!("拉起运行时（第 {attempt} 次）"));
    status.set_state("starting");
    status.set_activity("starting", None, None);
    let mut process = match RuntimeProcess::spawn(
        &command.program,
        &command.args,
        &command.env,
        Some(&prepared.plan.workspace),
        command.inherit_env,
    ) {
        Ok(process) => process,
        Err(e) => {
            let mut result = TaskResult::new(&task_id, TaskStatus::Failed, format!("无法拉起运行时：{e}"));
            result.blocker(
                "RUNTIME_SPAWN_FAILED",
                format!("{} 启动失败：{e}", command.program.display()),
            );
            result.policy = Some(prepared.plan.policy.clone());
            return AttemptEnd::Early { result, termination: process_termination_note(false, "未启动") };
        }
    };
    let pid = process.pid();
    status.status.runtime_pid = pid;
    let _ = sink.diagnostic(
        "info",
        None,
        &format!("运行时已启动：pid={pid:?} program={}", command.program.display()),
    );

    let (stdout, stdin, stderr) = process.take_stdio();
    let (transport, mut inbound) = transport::spawn(stdout, stdin);
    let stderr_tail = spawn_stderr_drain(stderr, prepared.run_dir.join("runtime.log"));
    let mut announced = AnnounceState::default();
    if let Some(path) = watcher.path() {
        let _ = sink.diagnostic(
            "info",
            None,
            &format!("取消文件：{}（启动时不存在，主控创建它即请求取消）", path.display()),
        );
    }

    let _ = sink.state(WorkerState::Running, "握手");
    status.set_state("running");
    let session_id = format!("saiku-{task_id}-{}", now_nanos());
    let init_params = serde_json::to_value(InitializeParams {
        cwd: prepared.plan.workspace.display().to_string(),
        provider: command.provider.clone(),
        model: command.model.clone(),
        reasoning_effort: command.reasoning_effort.clone(),
    })
    .unwrap_or(Value::Null);

    let mut runtime_version = None;
    match call_watched(
        &transport,
        &mut inbound,
        sink,
        projection,
        watcher,
        &mut announced,
        status,
        method::INITIALIZE,
        init_params,
        Duration::from_secs(prepared.config.timeouts.initialize_seconds),
    )
    .await
    {
        CallOutcome::Value(value) => {
            runtime_version = serde_json::from_value::<protocol::InitializeResult>(value)
                .ok()
                .map(|r| format!("{}/{}", r.server_info.name, r.server_info.version));
            if let RuntimeSpec::DshSdk { version, .. } = &prepared.config.runtime {
                // 握手里的版本恒为 0.0.1、不能当判据（参 AGENTS.md P2）；真正钉住的是安装版本。
                runtime_version = Some(format!("dsh {version} ({})", runtime_version.unwrap_or_default()));
            }
            let _ = sink.diagnostic(
                "info",
                None,
                &format!("握手完成，对侧自报 {}", runtime_version.clone().unwrap_or_default()),
            );
        }
        outcome => {
            let mut result = TaskResult::new(&task_id, TaskStatus::Unknown, String::new());
            result.session_id = Some(session_id.clone());
            result.runtime_version = runtime_version.clone();
            result.policy = Some(prepared.plan.policy.clone());
            apply_call_failure(&mut result, "initialize", outcome);
            let termination = shutdown_and_terminate(&transport, &mut process, &prepared.config.runtime).await;
            let _ = append_stderr(&mut result, &stderr_tail, sink).await;
            return AttemptEnd::Early { result, termination };
        }
    }

    let _ = sink.state(WorkerState::Running, "提交任务");
    let prompt_params = serde_json::to_value(SessionPromptParams {
        session_id: session_id.clone(),
        content_blocks: protocol::text_content_block(prompt),
    })
    .unwrap_or(Value::Null);

    match call_watched(
        &transport,
        &mut inbound,
        sink,
        projection,
        watcher,
        &mut announced,
        status,
        method::SESSION_PROMPT,
        prompt_params,
        Duration::from_secs(prepared.config.timeouts.prompt_seconds),
    )
    .await
    {
        CallOutcome::Value(_receipt) => {
            // 回执只是「已入队」。这里刻意不把它记成任何形式的完成。
            let _ = sink.diagnostic("info", None, "prompt 已入队（回执不代表模型已回答）");
            status.set_activity("model", None, None);
        }
        outcome => {
            let mut result = TaskResult::new(&task_id, TaskStatus::Unknown, String::new());
            result.session_id = Some(session_id.clone());
            result.runtime_version = runtime_version.clone();
            result.policy = Some(prepared.plan.policy.clone());
            apply_call_failure(&mut result, "session/prompt", outcome);
            let termination = shutdown_and_terminate(&transport, &mut process, &prepared.config.runtime).await;
            let _ = append_stderr(&mut result, &stderr_tail, sink).await;
            return AttemptEnd::Early { result, termination };
        }
    }

    // `session/wait` 自己的上限只是保险；真正的上限是任务墙钟预算与卡死判定。
    let wait_fut = transport.call(
        method::SESSION_WAIT,
        json!({ "sessionId": session_id }),
        Duration::from_secs(prepared.config.timeouts.wait_seconds.max(prepared.plan.timeout_seconds)),
    );
    tokio::pin!(wait_fut);
    let mut wait_done = false;
    let mut wait_error: Option<String> = None;
    let mut grace: Option<tokio::time::Instant> = None;
    // 本次运行开始前已有的结束原因：续跑时投影里还留着上一次的，判「这一次结束了没有」要排除它。
    let mut ends_before = count_ends(projection);
    // 轮询定时器必须**建在循环外面**：在 select 里 `sleep()` 每次迭代都会重建，
    // 而事件密集时每 25 ms 就来一条，那个 100 ms 的 sleep 永远走不完 ——
    // 取消文件于是永远读不到。踩过一次，症状是「取消请求发出去了，任务照跑」。
    let goal_spec = prepared.config.goal.clone();
    let mut goal_rounds: u32 = 0;
    let mut cancel_poll = tokio::time::interval(CANCEL_POLL);
    cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut heartbeat = tokio::time::interval(Duration::from_secs(prepared.config.liveness.heartbeat_seconds));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let outcome = loop {
        let ended_now = count_ends(projection) > ends_before;
        if ended_now {
            // 目标模式：DSH 的 goal-round-driver 会在 idle 之后自己注入下一轮。
            // 宿主在这里收工 = 把还在推进的目标连内核一起杀掉 —— 那正是旧版本
            // 「夜深了任务莫名变成 completed」的那一类。
            if goal_spec.is_some() && projection.goal_active() {
                goal_rounds += 1;
                ends_before = count_ends(projection);
                let _ = sink.diagnostic(
                    "info",
                    Some("GOAL_ROUND"),
                    &format!(
                        "目标仍在推进（第 {goal_rounds} 轮结束，DSH 报 {} 轮）：继续等下一轮",
                        projection.goal.as_ref().map(|g| g.rounds_started).unwrap_or(0)
                    ),
                );
                continue;
            }
            if wait_done {
                break RunOutcome::TurnEnded;
            }
        }
        if let Some(limit) = grace {
            if tokio::time::Instant::now() >= limit && !ended_now {
                break RunOutcome::NoTerminal;
            }
        }

        tokio::select! {
            biased;

            result = &mut wait_fut, if !wait_done => {
                wait_done = true;
                if let Err(e) = result {
                    wait_error = Some(e.to_string());
                }
                if count_ends(projection) <= ends_before {
                    // 目标 active 时 idle 可能只是轮间空隙，给宽一点；没有目标就守 3 秒。
                    let wait = if projection.goal_active() {
                        Duration::from_secs(120)
                    } else {
                        TERMINAL_GRACE
                    };
                    grace = Some(tokio::time::Instant::now() + wait);
                }
            }
            item = inbound.recv() => {
                match absorb(item, sink, projection, &mut announced, status) {
                    Absorbed::Ok => {}
                    Absorbed::Closed => break RunOutcome::RuntimeExited(
                        "运行时输出已关闭，但没有收到 turn/end".to_string()
                    ),
                    Absorbed::Fatal(reason) => break RunOutcome::Violation(reason),
                }
                status.flush(false);
                if !sink.stdout_alive() {
                    break RunOutcome::Cancelled("stdout 消费端已断开".to_string());
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                break RunOutcome::TimedOut;
            }
            _ = heartbeat.tick() => {
                status.status.usage = projection.usage.clone();
                status.status.goal = projection.goal.as_ref().map(|g| crate::status::GoalStatus {
                    phase: g.phase.clone().unwrap_or_else(|| "active".into()),
                    rounds: g.rounds_started,
                    objective: g.objective.clone(),
                    blocked_reason: g.blocked_reason.clone(),
                });
                if let Some(base) = &prepared.config.git_base {
                    status.status.counters.commits = git_commit_count(&prepared.plan.workspace, base);
                }
                status.flush(true);
                if let Some(reason) = status::stall_reason(&status.status, status::now_ms()) {
                    break RunOutcome::Stalled(reason);
                }
            }
            _ = cancel_poll.tick() => {
                match watcher.poll() {
                    CancelSignal::Requested(reason) => break RunOutcome::Cancelled(reason),
                    CancelSignal::Invalid(detail) => {
                        let _ = sink.diagnostic("warn", Some("CANCEL_FILE_INVALID"), &detail);
                    }
                    CancelSignal::None => {}
                }
            }
        }
    };

    let termination = shutdown_and_terminate(&transport, &mut process, &prepared.config.runtime).await;
    let stderr_text = stderr_tail.lock().await.clone();
    if !stderr_text.trim().is_empty() {
        let _ = sink.diagnostic(
            "warn",
            Some("RUNTIME_STDERR"),
            &format!("运行时 stderr（截断到 32 KiB，全文见 runtime.log）：{}", stderr_text.trim()),
        );
    }
    AttemptEnd::Ran { outcome, termination, runtime_version, session_id, wait_error }
}

/// 已结束的轮次数。续跑的新会话同样从第 1 轮开始，投影会把它并进同一个轮次视图
/// 并覆盖上一次的结束原因 —— 所以这里另外加上被覆盖的次数，保证计数只增不减。
fn count_ends(projection: &Projection) -> usize {
    projection.turns().iter().filter(|t| t.end.is_some()).count() + projection.ends_overwritten
}

/// 把最后一次运行的结局折成结果。
fn conclude(
    prepared: &Prepared,
    mut sink: EventSink,
    projection: Projection,
    mut status: StatusWriter,
    ended: AttemptEnd,
    exhausted: Option<&str>,
) -> i32 {
    let task_id = prepared.plan.task_id.clone();
    let run_dir = prepared.run_dir.clone();
    let (outcome, termination, runtime_version, session_id, wait_error) = match ended {
        AttemptEnd::Early { mut result, termination } => {
            collect_git_facts(prepared, &mut result);
            return finish(&mut sink, prepared, result, termination, &mut status);
        }
        AttemptEnd::Ran { outcome, termination, runtime_version, session_id, wait_error } => {
            (outcome, termination, runtime_version, session_id, wait_error)
        }
    };

    if let Some(error) = &wait_error {
        let _ = sink.diagnostic("warn", Some("RUNTIME_WAIT_ERROR"), error);
    }
    let _ = sink.state(WorkerState::Verifying, "收尾并采集证据");
    status.set_state("verifying");

    let mut result = TaskResult::new(&task_id, TaskStatus::Unknown, String::new());
    result.session_id = Some(session_id);
    result.runtime_version = runtime_version;
    result.policy = Some(prepared.plan.policy.clone());
    result.usage = projection.usage.clone();
    // 工人交回的是 `<saiku:result>` 契约块，不是一篇报告（参 `core::wire`）。
    // 块外文字（如果有）仍然整份留在 final-message.md —— 人要看细节时有地方看。
    //
    // 优先读 `wire.json`：那是 `saiku_report` 工具写下的（执行层校验 + 交完即结束本轮），
    // 比正文里的文本块可靠。工具没装上（旧运行时/插件激活失败）时退回解析正文。
    let wire_path = run_dir.join("wire.json");
    let tool_wire = match std::fs::read_to_string(&wire_path) {
        Ok(raw) => match serde_json::from_str::<saiku_core::wire::WireReport>(&raw) {
            Ok(report) => report.sanitize(),
            Err(e) => {
                result.unverified.push(format!(
                    "saiku_report 写出的 wire.json 解析失败（{e}）；本次改用正文里的契约块或原文"
                ));
                None
            }
        },
        Err(_) => None,
    };
    let full_text = projection.assistant_text();
    let (text_wire, remainder) = saiku_core::wire::extract(&full_text);
    let wire = tool_wire.or(text_wire);
    if let Some(w) = &wire {
        result.wire = Some(w.clone());
    }
    result.summary = match &result.wire {
        Some(w) if !w.did.is_empty() => summary_from_text(&w.did),
        _ => summary_from_text(if wire.is_some() { &remainder } else { &full_text }),
    };
    result.verification = build_verification(&prepared.plan, &projection, &run_dir);
    let final_message = run_dir.join("final-message.md");
    let _ = std::fs::write(&final_message, &full_text);
    result.artifacts = vec![
        saiku_core::result::ArtifactRef {
            kind: "events".to_string(),
            path: run_dir.join("events.jsonl").display().to_string(),
        },
        saiku_core::result::ArtifactRef {
            kind: "final-message".to_string(),
            path: final_message.display().to_string(),
        },
    ];
    if wire_path.is_file() {
        result.artifacts.push(saiku_core::result::ArtifactRef {
            kind: "wire".to_string(),
            path: wire_path.display().to_string(),
        });
    }
    if projection.orphans > 0 {
        // 真实日志里稳定存在少量没有结果的调用，所以只报数字，不判失败。
        let _ = sink.diagnostic(
            "warn",
            Some("ORPHAN_TOOL_RESULTS"),
            &format!("有 {} 条工具结果没有对应的调用记录", projection.orphans),
        );
    }
    // 模型侧的失败要分两种，混在一起会把「重试过但自起了」的任务判成失败：
    // - **最终失败**：轮次以 `error` 收尾 —— 那才是失败原因。
    // - **中途失败**：DSH 的 llm-retry 在步边界重试后自己好了 —— 只算「重试过」。
    //   它已经由 `StatusWriter::observe` 实时记进 `counters.model_retries` 与 `notice`。
    //
    // 这条区别是用户 2026-10-14 点名的场景：断网五分钟、限流、provider 抖动之后
    // 运行时自己起来了的任务**不该**报失败 —— 真正要报的是「从动到不动」。
    let ended_in_error = projection.last_end().map(|e| e.kind.as_str()) == Some("error");
    if !projection.failures.is_empty() {
        let text = projection
            .failures
            .iter()
            .map(|f| f.message.as_str())
            .collect::<Vec<_>>()
            .join(" / ");
        // 结构化字段优先，**两个位置都看**：`turn/end` 的 `reason.error.code` 最权威，
        // 其次是 `assistant/attempt` 里那条 `failure.code`（真实会话两处都给）。
        // 实测教训：一条月度额度用尽的 message 里含 "429"，只按原文会判成「限流、
        // 等会儿再派」—— 而 `code:"QUOTA"` 说的是「重派无用」。
        let provider_code = projection
            .last_end()
            .and_then(|e| e.code.clone())
            .or_else(|| projection.failures.iter().rev().find_map(|f| f.code.clone()));
        let class = saiku_core::failure::classify_with(
            projection.last_end().and_then(|e| e.status),
            provider_code.as_deref(),
            &text,
        );
        if ended_in_error {
            // 归成一个可判定的码：调度者要的回答是「要不要再派一次」，不是一段英文。
            // 结构化的 `code`/`status` 优先，猜英文只是兜底（参 core::failure）。
            result.blocker(class.code, text);
        } else {
            // 不是失败，但要留痕：主控该知道这条路径被打断过。
            result.unverified.push(format!(
                "运行中发生过 {} 次模型侧失败（最近一次 {}），运行时自行重试后继续 —— 不是本次运行的结果：{}",
                projection.failures.len(),
                class.code,
                status::clip(&text, 140)
            ));
        }
    }
    if prepared.plan.acceptance.is_empty() {
        result.unverified.push(
            "任务书没有声明验收项：completed 只表示内核正常终止，不代表行为已验证".to_string(),
        );
    }
    // 执行层拦不住的授权项逐条落进 `unverified`：这份结果不该让人以为「策略留档 = 已隔离」。
    for note in &prepared.guard_notes {
        result.unverified.push(note.clone());
    }
    if status.status.attempt > 1 {
        result.unverified.push(format!(
            "本任务续跑过（共 {} 次运行）：续跑不是 exactly-once，前一次未提交的改动由后一次接手",
            status.status.attempt
        ));
    }
    collect_git_facts(prepared, &mut result);

    // 先记下来：下面的 match 会把 outcome 里的字符串移出去。
    let was_cancelled = matches!(outcome, RunOutcome::Cancelled(_));

    result.status = match outcome {
        RunOutcome::TurnEnded if exhausted == Some("TOOL_CALL_AS_TEXT") => {
            result.blocker("TOOL_CALL_AS_TEXT", "模型把工具调用当成正文吐出后收工，续跑次数已用尽");
            TaskStatus::Failed
        }
        // 目标的终态优先于 turn/end 的措辞：模型可能把 blocked 的那一轮说成 completed。
        RunOutcome::TurnEnded if projection.goal_phase() == Some("blocked") => {
            let reason = projection
                .goal
                .as_ref()
                .and_then(|g| g.blocked_reason.clone())
                .unwrap_or_else(|| "目标报告受阻".into());
            result.blocker("GOAL_BLOCKED", format!("目标受阻：{reason}"));
            TaskStatus::Blocked
        }
        RunOutcome::TurnEnded if projection.goal_active() => {
            result.blocker("GOAL_UNFINISHED", "目标仍 active，但这次运行已到收尾条件（轮数或预算）");
            TaskStatus::Blocked
        }
        RunOutcome::TurnEnded => match projection.last_end() {
            None => {
                result.blocker("NO_TERMINAL", "运行时已空闲，但没有收到 turn/end");
                TaskStatus::Unknown
            }
            Some(end) => match end.kind.as_str() {
                "completed" => {
                    // 验收的结论也留一条 blocker：没有它，一条验收失败的任务在
                    // 状态面上只有 `failed` 一个词、`last_error` 是空的，调度者
                    // 还得回去读 result.json 才知道是哪条命令没过。
                    if let Some((code, message)) = acceptance_blocker(&result.verification) {
                        result.blocker(code, message);
                    }
                    result.derive_status_from_verification()
                }
                "blocked" => {
                    result.blocker(
                        "TURN_BLOCKED",
                        end.message.clone().unwrap_or_else(|| "运行时报告受阻".into()),
                    );
                    TaskStatus::Blocked
                }
                "error" => {
                    if projection.failures.is_empty() {
                        result.blocker(
                            "TURN_ERROR",
                            end.message.clone().unwrap_or_else(|| "运行时报告错误".into()),
                        );
                    }
                    TaskStatus::Failed
                }
                "max-tokens" => {
                    result.blocker("MAX_TOKENS", "至少一步撞到了输出上限，结果可能不完整");
                    TaskStatus::Blocked
                }
                "aborted" | "interrupted" => {
                    result.blocker(
                        "TURN_INTERRUPTED",
                        end.message.clone().unwrap_or_else(|| "轮次被中断".into()),
                    );
                    TaskStatus::Cancelled
                }
                other => {
                    result.blocker("TURN_UNKNOWN_REASON", format!("未处理的 turn/end 原因 `{other}`"));
                    TaskStatus::Failed
                }
            },
        },
        RunOutcome::Stalled(reason) => {
            result.blocker("STALLED", format!("{reason}；续跑次数已用尽"));
            TaskStatus::Failed
        }
        RunOutcome::Cancelled(reason) => {
            result.blocker("CANCELLED", reason);
            TaskStatus::Cancelled
        }
        RunOutcome::TimedOut => {
            result.blocker(
                "TASK_TIMEOUT",
                format!("超过墙钟预算 {} 秒", prepared.plan.timeout_seconds),
            );
            TaskStatus::TimedOut
        }
        RunOutcome::Violation(reason) => {
            result.blocker("PROTOCOL_ERROR", reason);
            TaskStatus::Failed
        }
        RunOutcome::RuntimeExited(reason) => {
            result.blocker("RUNTIME_EXITED", reason);
            TaskStatus::Unknown
        }
        RunOutcome::NoTerminal => {
            result.blocker("NO_TERMINAL", "运行时已空闲，但没有收到 turn/end");
            TaskStatus::Unknown
        }
    };

    // 工人说「有件事要你定」时，这次就不算完成 —— 即便轮次以 completed 收尾。
    // 「问完顺便宣布成功」是这类协议最常见的假成功，必须由 Saiku 按住。
    apply_worker_ask(&mut result);
    // 工人模式是**要求**交契约块的；没交就是协议没走通。不判失败（活可能真干完了），
    // 但要留痕，让调度者知道这次得自己读 final-message.md。
    if prepared.config.prompt_scope == saiku_core::agent::PromptScope::Worker
        && result.wire.is_none()
        && !projection.assistant_text().trim().is_empty()
    {
        result.unverified.push(
            "工人没有给出 <saiku:result> 契约块；summary 取自原文，调度者需要读 final-message.md".to_string(),
        );
    }

    if was_cancelled && !termination.exited {
        result.blocker("CANCEL_NOT_CONFIRMED", termination.detail.clone());
    }

    finish(&mut sink, prepared, result, termination, &mut status)
}

/// 契约块里的 `ask` 非空 = 工人在等人，不是「做完了」。
///
/// 两条实测：
/// - 轮次 `completed` 但 `ask` 非空 → `blocked`（「问完顺便宣布成功」必须按住）；
/// - 验收没过（`ACCEPTANCE_FAILED`）但 `ask` 非空也要 `blocked` —— 2026-12-11 真机
///   实测：Windows 沙箱 `grantWrite` 失败让 shell 起不来，工人写 `ask` 请人修环境，
///   如果只报 `failed`，调度者会去重派，而真正该做的是人修环境。
///   只有「纯验收失败」才升级：模型真失败（`MODEL_*` 等）仍按失败报。
fn apply_worker_ask(result: &mut TaskResult) {
    let Some(wire) = &result.wire else { return };
    if !wire.needs_decision() {
        return;
    }
    let acceptance_only = result.status == TaskStatus::Failed
        && result.blockers.iter().all(|b| b.code.starts_with("ACCEPTANCE_"));
    if result.status == TaskStatus::Completed || acceptance_only {
        result.blocker("WORKER_ASKED", format!("工人需要决定：{}", wire.ask.join("；")));
        result.status = TaskStatus::Blocked;
    }
}

/// 工具调用被当正文吐出（Ether 实测：`<｜DSML｜tool_calls>` 没被解析，运行时把它当最终回复收工）。
/// 只看最后一轮正文的末尾：中途出现过但最终正常收尾的不算（Ether runner 同款判据）。
fn tool_call_as_text(projection: &Projection) -> bool {
    let Some(turn) = projection.turns().last() else { return false };
    if turn.end.as_ref().map(|e| e.kind.as_str()) != Some("completed") {
        return false;
    }
    let text = turn.assistant.text();
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(4000)..].iter().collect();
    tail.contains("DSML｜tool_calls") || tail.contains("<｜tool▁calls▁begin｜>")
}

/// `git rev-list --count <base>..HEAD`。不是 git 仓或基线不存在时返回 None。
fn git_commit_count(workspace: &Path, base: &str) -> Option<u64> {
    let out = saiku_dsh::process::no_window(&mut std::process::Command::new("git"))
        .arg("-C")
        .arg(workspace)
        .args(["rev-list", "--count", &format!("{base}..HEAD")])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn git_lines(workspace: &Path, args: &[&str]) -> Option<Vec<String>> {
    let out = saiku_dsh::process::no_window(&mut std::process::Command::new("git"))
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// 回报里「Saiku 采集的事实」：提交、相对基线的变更、未提交文件。不信模型自报。
fn collect_git_facts(prepared: &Prepared, result: &mut TaskResult) {
    let Some(base) = &prepared.config.git_base else { return };
    let ws = &prepared.plan.workspace;
    if let Some(commits) = git_lines(ws, &["log", "--format=%h %s", &format!("{base}..HEAD")]) {
        result.commits = commits;
    }
    let mut changes = Vec::new();
    if let Some(lines) = git_lines(ws, &["diff", "--name-status", &format!("{base}...HEAD")]) {
        for line in lines {
            let mut parts = line.split('\t');
            let code = parts.next().unwrap_or("");
            let path = parts.last().unwrap_or("").to_string();
            let kind = match code.chars().next() {
                Some('A') => "added",
                Some('D') => "deleted",
                Some('M') | Some('R') | Some('C') => "modified",
                _ => "unknown",
            };
            changes.push(saiku_core::result::ChangeRecord {
                path,
                kind: kind.to_string(),
                evidence: Some(format!("git diff --name-status {base}...HEAD")),
            });
        }
    }
    if let Some(lines) = git_lines(ws, &["status", "--porcelain"]) {
        for line in lines {
            changes.push(saiku_core::result::ChangeRecord {
                path: line.get(3..).unwrap_or("").to_string(),
                kind: "uncommitted".to_string(),
                evidence: Some(format!("git status --porcelain：{}", line.get(..2).unwrap_or(""))),
            });
        }
    }
    result.changes = changes;
}

/// 收尾阶段的结论。
enum RunOutcome {
    TurnEnded,
    Stalled(String),
    Cancelled(String),
    TimedOut,
    Violation(String),
    RuntimeExited(String),
    NoTerminal,
}

/// 入站消息的处理结果。
enum Absorbed {
    Ok,
    Closed,
    Fatal(String),
}

fn absorb(
    item: Option<Inbound>,
    sink: &mut EventSink,
    projection: &mut Projection,
    announced: &mut AnnounceState,
    status: &mut StatusWriter,
) -> Absorbed {
    match item {
        None | Some(Inbound::Eof) => Absorbed::Closed,
        Some(Inbound::Fatal { message }) => Absorbed::Fatal(format!("读取运行时输出失败：{message}")),
        // SDK 独占 stdout，非 JSON 行就是协议违规。静默跳过会把「协议已经不对了」
        // 这种状态留到后面以别的形式爆出来，那时原因就难找了。
        Some(Inbound::ProtocolError { message }) => Absorbed::Fatal(message),
        Some(Inbound::UnmatchedResponse { id }) => {
            Absorbed::Fatal(format!("收到没有对应在途请求的响应（id={id}）"))
        }
        Some(Inbound::ServerRequest { id, method }) => {
            let _ = sink.diagnostic(
                "warn",
                Some("SERVER_REQUEST"),
                &format!("运行时发来请求 `{method}`（id={id}）；已按协议回 -32601"),
            );
            Absorbed::Ok
        }
        Some(Inbound::Notification { method: name, params }) => {
            if name == protocol::notification::SESSION_EVENT {
                // **先落原始帧再解析**：解析失败时它才是唯一的证据（§9.2 要求
                // 「原始事件保留可诊断信息」，而逐 token 的形状至今没核实过）。
                raw_log(&params);
                match serde_json::from_value::<SessionEventParams>(params) {
                    Ok(parsed) => {
                        status.observe(&parsed.event);
                        projection.apply_notification(&parsed);
                        mirror_tools(sink, projection, announced);
                    }
                    Err(e) => {
                        let _ = sink.diagnostic(
                            "warn",
                            Some("SESSION_EVENT_SHAPE"),
                            &format!("session.event 参数无法解析：{e}"),
                        );
                    }
                }
            }
            Absorbed::Ok
        }
    }
}

/// 已通报过的工具事件。工具调用与结果分别追踪：结果可能比调用晚到很多，
/// 用同一份集合会让「结果先到、调用后到」这种情况漏报。
#[derive(Default)]
struct AnnounceState {
    calls: BTreeSet<String>,
    results: BTreeSet<String>,
}

/// 原始 DSH 帧的落盘，**默认关闭**。
///
/// 为什么默认关：逐 token 的增量帧会让它比 `events.jsonl` 大一个量级，而日常排查
/// 用不到。为什么要留：产品事件是**投影之后**的形状，「协议到底长什么样」只能看原始
/// 帧 —— 而 §9.2 要求原始事件保留可诊断信息，在核实之前那条一直没有落地。
///
/// 打开：`SAIKU_RAW_EVENTS=<路径>`。写失败不改任务结论 —— 它是证据，不是判据。
///
/// 走进程级单例而不是层层传参：它是一条**与任务逻辑无关的诊断旁路**，为了它去改
/// 三个函数签名只会让主路径更难读。
fn raw_log(value: &Value) {
    use std::sync::{Mutex, OnceLock};
    static LOG: OnceLock<Mutex<Option<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let log = LOG.get_or_init(|| {
        let writer = std::env::var_os("SAIKU_RAW_EVENTS")
            .filter(|p| !p.is_empty())
            .and_then(|path| match std::fs::File::create(&path) {
                Ok(file) => Some(std::io::BufWriter::new(file)),
                Err(e) => {
                    eprintln!(
                        "saiku: 打不开原始事件日志 {}：{e}",
                        std::path::Path::new(&path).display()
                    );
                    None
                }
            });
        Mutex::new(writer)
    });
    if let Ok(mut guard) = log.lock() {
        if let Some(writer) = guard.as_mut() {
            let _ = writeln!(writer, "{value}");
            let _ = writer.flush();
        }
    }
}

/// 把新出现的工具调用/结果镜像成产品事件。已通报过的不重复发。
fn mirror_tools(sink: &mut EventSink, projection: &Projection, announced: &mut AnnounceState) {
    for turn in projection.turns() {
        for tool in &turn.tools {
            if tool.call_id.is_empty() {
                continue;
            }
            if !announced.calls.contains(&tool.call_id) {
                let summary = tool
                    .command()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format!("{} 调用", tool.name));
                if sink.tool_call(&tool.call_id, &tool.name, &summary) == WriteOutcome::StdoutBroken {
                    return;
                }
                announced.calls.insert(tool.call_id.clone());
            }
            if let Some(outcome) = &tool.outcome {
                if !announced.results.contains(&tool.call_id) {
                    let status = if outcome.is_error {
                        "error"
                    } else {
                        match outcome.exit_code {
                            Some(0) | None => "ok",
                            Some(_) => "failed",
                        }
                    };
                    let summary = match outcome.exit_code {
                        Some(code) => format!("退出码 {code}"),
                        None => outcome.text.lines().next().unwrap_or("").to_string(),
                    };
                    if sink.tool_result(&tool.call_id, &tool.name, status, &summary)
                        == WriteOutcome::StdoutBroken
                    {
                        return;
                    }
                    announced.results.insert(tool.call_id.clone());
                }
            }
        }
    }
}

/// 断言式地等一个请求的响应，同时在途消费入站消息。
///
/// 不能只 `await` 那个请求：那样一来，运行时的协议违规、进程退出与取消请求
/// 都要等到调用超时才被发现 —— 而它们本该立刻改变结论。
#[allow(clippy::too_many_arguments)]
async fn call_watched(
    transport: &Arc<Transport>,
    inbound: &mut mpsc::UnboundedReceiver<Inbound>,
    sink: &mut EventSink,
    projection: &mut Projection,
    watcher: &mut CancelWatcher,
    announced: &mut AnnounceState,
    status: &mut StatusWriter,
    method_name: &str,
    params: Value,
    timeout: Duration,
) -> CallOutcome {
    let future = transport.call(method_name, params, timeout);
    tokio::pin!(future);
    // 同主循环：定时器建在循环外面，否则事件密集时它永远走不完。
    let mut cancel_poll = tokio::time::interval(CANCEL_POLL);
    cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            result = &mut future => {
                return match result {
                    Ok(value) => CallOutcome::Value(value),
                    Err(DshError::Timeout(m)) => CallOutcome::Failed(
                        "RUNTIME_TIMEOUT".to_string(),
                        format!("等待 `{m}` 响应超时（{} ms）", timeout.as_millis()),
                    ),
                    Err(DshError::Exited) => CallOutcome::Failed(
                        "RUNTIME_EXITED".to_string(),
                        format!("等待 `{method_name}` 时运行时进程退出了"),
                    ),
                    Err(DshError::Io(e)) => CallOutcome::Failed(
                        "RUNTIME_IO".to_string(),
                        format!("`{method_name}` 写入失败：{e}"),
                    ),
                    Err(DshError::Protocol(e)) => CallOutcome::Failed("PROTOCOL_ERROR".to_string(), e),
                    Err(DshError::Remote { code: rpc_code, message }) => CallOutcome::Failed(
                        "RUNTIME_REMOTE_ERROR".to_string(),
                        format!("`{method_name}` 被拒绝：code={rpc_code} message={message}"),
                    ),
                };
            }
            item = inbound.recv() => {
                match absorb(item, sink, projection, announced, status) {
                    Absorbed::Ok => {}
                    Absorbed::Closed => return CallOutcome::Failed(
                        "RUNTIME_EXITED".to_string(),
                        format!("等待 `{method_name}` 时运行时输出已关闭"),
                    ),
                    Absorbed::Fatal(reason) => return CallOutcome::Failed("PROTOCOL_ERROR".to_string(), reason),
                }
                if !sink.stdout_alive() {
                    return CallOutcome::Cancelled("stdout 消费端已断开".to_string());
                }
            }
            _ = cancel_poll.tick() => {
                match watcher.poll() {
                    CancelSignal::Requested(reason) => return CallOutcome::Cancelled(reason),
                    CancelSignal::Invalid(detail) => {
                        let _ = sink.diagnostic("warn", Some("CANCEL_FILE_INVALID"), &detail);
                    }
                    CancelSignal::None => {}
                }
            }
        }
    }
}

enum CallOutcome {
    Value(Value),
    Failed(String, String),
    Cancelled(String),
}

fn apply_call_failure(result: &mut TaskResult, stage: &str, outcome: CallOutcome) {
    match outcome {
        CallOutcome::Value(_) => {}
        CallOutcome::Failed(blocker_code, message) => {
            result.summary = format!("在 `{stage}` 阶段失败：{message}");
            result.blocker(&blocker_code, message);
            // 运行时没能完成这个阶段（协议违规、进程退出、超时、远端拒绝），
            // 结论是 failed 而不是 unknown：unknown 留给「跑完了但看不出结果」。
            result.status = TaskStatus::Failed;
        }
        CallOutcome::Cancelled(reason) => {
            result.summary = format!("在 `{stage}` 阶段被取消：{reason}");
            result.status = TaskStatus::Cancelled;
            result.blocker("CANCELLED", reason);
        }
    }
}

/// 有序收尾：先请对端关闭，再结束进程树，并确认它真的退出了。
async fn shutdown_and_terminate(
    transport: &Arc<Transport>,
    process: &mut RuntimeProcess,
    runtime: &RuntimeSpec,
) -> ProcessTermination {
    if let Ok(Some(status)) = process.try_exit_status() {
        return ProcessTermination {
            exited: true, detail: format!("运行时已自然退出（{status}）"),
            abnormal: !status.success(), exit_code: status.code(),
        };
    }
    // 2026-10-20 真内核 17 条负例里两次复现：Windows DSH 0.2.1-alpha.2 的
    // shutdown 清理触发 libuv 关闭断言（0xc0000409）。结果与 wait 回执已收齐后
    // 直接收进程树，绕过上游坏掉的清理路径；不改 DSH、不把崩溃说成正常退出。
    if cfg!(windows) && matches!(runtime, RuntimeSpec::DshSdk { version, .. } if version == "0.2.1-alpha.2") {
        let termination = process.terminate_tree(TERMINATE_GRACE).await;
        return ProcessTermination {
            exited: termination.exited,
            detail: format!("Windows DSH 使用进程树收尾（绕过 SDK shutdown 的 libuv 崩溃）：{}", termination.detail),
            abnormal: false, exit_code: None,
        };
    }
    // `shutdown` 是礼貌请求；对端不退，后面的结束才是实际手段。
    let shutdown = transport
        .call(method::SHUTDOWN, Value::Null, Duration::from_secs(5))
        .await;
    if shutdown.is_ok()
        && let Ok(Some(status)) = process.wait_for_exit(Duration::from_secs(2)).await
    {
        return ProcessTermination {
            exited: true,
            detail: format!("运行时自然退出（{status}）"),
            abnormal: !status.success(),
            exit_code: status.code(),
        };
    }
    let termination = process.terminate_tree(TERMINATE_GRACE).await;
    ProcessTermination {
        exited: termination.exited,
        detail: termination.detail,
        abnormal: false,
        exit_code: None,
    }
}

struct ProcessTermination {
    exited: bool,
    detail: String,
    abnormal: bool,
    exit_code: Option<i32>,
}

fn process_termination_note(exited: bool, detail: &str) -> ProcessTermination {
    ProcessTermination { exited, detail: detail.to_string(), abnormal: false, exit_code: None }
}

fn spawn_stderr_drain(stderr: ChildStderr, log_path: PathBuf) -> Arc<Mutex<String>> {
    let buffer = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&buffer);
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        // 全文另存 runtime.log（追加：续跑的几次运行写在同一个文件里）。
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    if let Some(file) = log.as_mut() {
                        let _ = file.write_all(line.as_bytes());
                    }
                    let mut guard = sink.lock().await;
                    // 上界：崩溃时的堆栈可能很长，但结果文件不该被它撑爆。
                    if guard.len() < 32 * 1024 {
                        guard.push_str(&line);
                    }
                }
                Err(_) => break,
            }
        }
    });
    buffer
}

async fn append_stderr(
    result: &mut TaskResult,
    stderr_tail: &Arc<Mutex<String>>,
    sink: &mut EventSink,
) -> Result<(), ()> {
    let text = stderr_tail.lock().await.clone();
    if text.trim().is_empty() {
        return Ok(());
    }
    let _ = sink.diagnostic(
        "warn",
        Some("RUNTIME_STDERR"),
        &format!("运行时 stderr（截断到 32 KiB）：{}", text.trim()),
    );
    result
        .unverified
        .push(format!("运行时 stderr 有输出，见事件日志：{}", text.trim().lines().next().unwrap_or("")));
    Ok(())
}

/// 组装验收证据：**只读工具执行记录**，不自己再跑一遍命令。
fn build_verification(
    plan: &ExecutionPlan,
    projection: &Projection,
    run_dir: &Path,
) -> Vec<VerificationRecord> {
    let evidence = format!("原始事件：{}", run_dir.join("events.jsonl").display());
    plan.acceptance
        .iter()
        .map(|acceptance| match acceptance {
            Acceptance::Command { id, command, cwd, .. } => {
                let executed = projection
                    .turns()
                    .iter()
                    .flat_map(|turn| turn.tools.iter())
                    .filter(|tool| tool.command().is_some_and(|c| command_matches(c, command)))
                    .next_back();
                match executed {
                    None => VerificationRecord {
                        id: id.clone(),
                        kind: VerificationKind::Command,
                        command: Some(command.clone()),
                        cwd: cwd.as_ref().map(|c| c.display().to_string()),
                        exit_code: None,
                        evidence: Some(evidence.clone()),
                        outcome: VerificationOutcome::NotRun,
                        detail: Some("没有观察到与该命令匹配的工具执行记录".to_string()),
                    },
                    Some(tool) => {
                        let (outcome, exit_code, detail) = match &tool.outcome {
                            None => (
                                VerificationOutcome::NotRun,
                                None,
                                Some("工具被调用但没有结果记录".to_string()),
                            ),
                            Some(outcome) if outcome.is_error => (
                                VerificationOutcome::Failed,
                                outcome.exit_code,
                                Some("工具报错结束".to_string()),
                            ),
                            Some(outcome) => match outcome.exit_code {
                                Some(0) => (VerificationOutcome::Passed, Some(0), None),
                                Some(code) => (
                                    VerificationOutcome::Failed,
                                    Some(code),
                                    Some(format!("退出码 {code}")),
                                ),
                                None => (
                                    VerificationOutcome::NotRun,
                                    None,
                                    Some("结果里没有退出码，无法判定".to_string()),
                                ),
                            },
                        };
                        VerificationRecord {
                            id: id.clone(),
                            kind: VerificationKind::Command,
                            command: Some(command.clone()),
                            cwd: cwd.as_ref().map(|c| c.display().to_string()),
                            exit_code,
                            evidence: Some(evidence.clone()),
                            outcome,
                            detail,
                        }
                    }
                }
            }
            Acceptance::Manual { id, description } => VerificationRecord {
                id: id.clone(),
                kind: VerificationKind::Manual,
                command: None,
                cwd: None,
                exit_code: None,
                evidence: None,
                outcome: VerificationOutcome::Pending,
                detail: Some(format!("等待主控或人工判断：{description}")),
            },
        })
        .collect()
}

/// 验收没全过时留一条可判定的 blocker（PRODUCT_PLAN §6.3、§6.5.5）。
///
/// 为什么必须有：`derive_status_from_verification` 只给终态、不写原因 —— 一条
/// 验收失败的任务在 `status.json` 里只有 `failed` 一个词、`last_error` 是空的，
/// 调度者得回去读 `result.json` 才知道是哪条命令、退出码多少。那正是「不要回去
/// 找日志」要消掉的一步。
///
/// 顺序与 `derive_status_from_verification` 一致：先 failed，再 pending/not-run。
fn acceptance_blocker(verification: &[VerificationRecord]) -> Option<(&'static str, String)> {
    let describe = |record: &VerificationRecord| match record.exit_code {
        Some(code) => format!("{}（退出 {code}）", record.id),
        None => record.id.clone(),
    };
    let failed: Vec<String> = verification
        .iter()
        .filter(|v| v.outcome == VerificationOutcome::Failed)
        .map(describe)
        .collect();
    if !failed.is_empty() {
        return Some(("ACCEPTANCE_FAILED", format!("验收未通过：{}", failed.join("、"))));
    }
    let unfinished: Vec<String> = verification
        .iter()
        .filter(|v| matches!(v.outcome, VerificationOutcome::Pending | VerificationOutcome::NotRun))
        .map(describe)
        .collect();
    if !unfinished.is_empty() {
        return Some(("ACCEPTANCE_UNFINISHED", format!("验收没执行或还在等人工：{}", unfinished.join("、"))));
    }
    None
}

/// M1 的命令匹配规则：把空白折叠后，整串相等，**或者某个 shell 片段相等**。
///
/// 片段按 `&&`、`;`、`|`、换行切开 —— 这样 `cd x && cargo test y` 能命中，
/// 而 `echo cargo test y` 不会（后缀匹配会把它当成命中，那是误报）。
/// 刻意保守而不是做模糊匹配：把「有点像」当成命中，会让验收在没人察觉的
/// 情况下通过。M2 接真实内核时按实际执行记录收紧。
fn command_matches(executed: &str, expected: &str) -> bool {
    fn normalize(raw: &str) -> String {
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    let expected = normalize(expected);
    if expected.is_empty() {
        return false;
    }
    let executed = normalize(executed);
    if executed == expected {
        return true;
    }
    executed
        .split([';', '\n'])
        .flat_map(|part| part.split("&&"))
        .flat_map(|part| part.split("||"))
        .flat_map(|part| part.split('|'))
        .map(str::trim)
        .any(|segment| segment == expected)
}

fn summary_from_text(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "运行时没有产出助手正文".to_string();
    }
    const LIMIT: usize = 4000;
    if text.chars().count() <= LIMIT {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(LIMIT).collect();
        out.push_str("…（已截断）");
        out
    }
}

fn finish(
    sink: &mut EventSink,
    prepared: &Prepared,
    mut result: TaskResult,
    termination: ProcessTermination,
    status: &mut StatusWriter,
) -> i32 {
    result.runtime_exit_code = termination.exit_code;
    if termination.abnormal {
        // 2026-10-15 实测：DSH 写完结果后 libuv 以 0xc0000409 崩溃。
        // 输出可保留，但不能把「正文完成」冒充「运行时正常退出」。
        result.blocker("RUNTIME_SHUTDOWN_FAILED", termination.detail.clone());
        if result.status == TaskStatus::Completed {
            result.status = TaskStatus::Failed;
        }
    }
    // 交件：验收回答「做得对不对」，交付物回答「东西在哪」。模型自报不算 ——
    // 文件不存在或为空就是没交，哪怕正文说了一百遍「报告已生成」。
    for rel in &prepared.plan.deliverables {
        let path = if rel.is_absolute() {
            rel.clone()
        } else {
            prepared.plan.workspace.join(rel)
        };
        let present = std::fs::metadata(&path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false);
        result.artifacts.push(saiku_core::result::ArtifactRef {
            kind: "deliverable".to_string(),
            path: path.display().to_string(),
        });
        if !present {
            result.blocker(
                "DELIVERABLE_MISSING",
                format!("约定的交付物不存在或为空：{}", rel.display()),
            );
            if result.status == TaskStatus::Completed {
                result.status = TaskStatus::Blocked;
            }
        }
    }
    let _ = sink.diagnostic(
        if termination.exited && !termination.abnormal { "info" } else { "warn" },
        Some("RUNTIME_TERMINATION"),
        &termination.detail,
    );

    // 先把结果写盘，再发 result 事件：让 stdout 上的结论与磁盘上的文件永远一致。
    //
    // 两处写入都必须成功才允许退 0：
    // - 状态目录里的运行记录 —— 没有它，同一个 task_id 下一次会被**重跑一遍**，
    //   那正是「不自动重跑」这条规则要防的事。
    // - `--result` 指定的交付物 —— 主控拿不到就不能算完成。
    let mut write_failure: Option<String> = None;
    let run_record = prepared.run_dir.join("result.json");
    if let Err(e) = write_result_file(&run_record, &result) {
        write_failure = Some(format!("写入状态记录 {} 失败：{e}", run_record.display()));
    }
    if let Some(path) = &prepared.result_path {
        if let Err(e) = write_result_file(path, &result) {
            write_failure = Some(match write_failure {
                Some(previous) => format!("{previous}；写入交付物 {} 失败：{e}", path.display()),
                None => format!("写入交付物 {} 失败：{e}", path.display()),
            });
        }
    }
    if let Some(detail) = write_failure {
        result.blocker("RESULT_WRITE_FAILED", detail);
        result
            .unverified
            .push("结果没有完整落盘：不能仅凭 stdout 判定本任务完成".to_string());
        result.status = TaskStatus::Unknown;
    }

    let _ = sink.state(WorkerState::Terminal, &format!("终态 {}", result.status.as_str()));
    let _ = sink.result(&result);
    if sink.format().is_text() {
        // 一般模式：stdout 是给人看的回答。正文在这里一次性打出来 ——
        // 事件流里没有逐 token 通道（§6.3），所以只能收尾时给全文。
        println!("{}", result.summary.trim());
        // 失败时给一行原因，别让退出码成为唯一的线索。
        if result.status != TaskStatus::Completed {
            if let Some(b) = result.blockers.first() {
                eprintln!("{}: {}", b.code, status::clip(&b.message, 200));
            }
        }
    }
    // 状态文件最后一个写：读者看到 terminal 时，result.json 一定已经在了。
    if result.status != TaskStatus::Completed {
        if let Some(b) = result.blockers.first() {
            status.error(&b.code, &b.message);
        }
    }
    status.status.usage = result.usage.clone();
    if prepared.config.git_base.is_some() {
        status.status.counters.commits = Some(result.commits.len() as u64);
    }
    status.status.terminal = Some(true);
    status.set_activity("idle", None, None);
    status.set_state(result.status.as_str());
    result.status.exit_code()
}

fn emit_spec_error(error: &SpecError) {
    let payload = json!({
        "schema_version": saiku_core::SCHEMA_VERSION,
        "type": "spec_error",
        "data": { "code": error.code, "message": error.message },
    });
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{payload}");
}

fn describe_paths(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        "（无）".to_string()
    } else {
        paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
    }
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_matching_is_exact_or_per_shell_segment() {
        assert!(command_matches("cargo test session_filter", "cargo test session_filter"));
        assert!(command_matches("cargo   test  session_filter", "cargo test session_filter"));
        // 组合命令：命中其中一段就算命中。
        assert!(command_matches("cd crates && cargo test session_filter", "cargo test session_filter"));
        assert!(command_matches("cargo test session_filter; echo done", "cargo test session_filter"));
        // 关键负例：只沾一点边的不能算命中。
        assert!(!command_matches("echo cargo test session_filter", "cargo test session_filter"));
        assert!(!command_matches("cargo test", "cargo test session_filter"));
        assert!(!command_matches("anything", ""));
    }

    #[test]
    fn summary_is_truncated_with_a_visible_marker() {
        let mut projection = Projection::new();
        let long = "字".repeat(5000);
        projection.apply(&serde_json::json!({
            "type":"assistant/message","turn":1,"step":1,
            "message":{"content":[{"type":"text","text":long}]}
        }));
        let summary = summary_from_text(&projection.assistant_text());
        assert!(summary.ends_with("…（已截断）"));
        assert!(summary.chars().count() < 5000);
    }

    #[test]
    fn empty_projection_says_so_instead_of_faking_a_summary() {
        let projection = Projection::new();
        assert_eq!(summary_from_text(&projection.assistant_text()), "运行时没有产出助手正文");
    }

    #[test]
    fn an_ask_escalates_completed_and_acceptance_only_failures_to_blocked() {
        use saiku_core::wire::WireReport;
        let ask = || Some(WireReport { ask: vec!["修环境".into()], ..Default::default() });

        let mut completed = TaskResult::new("t", TaskStatus::Completed, "");
        completed.wire = ask();
        apply_worker_ask(&mut completed);
        assert_eq!(completed.status, TaskStatus::Blocked);
        assert!(completed.blockers.iter().any(|b| b.code == "WORKER_ASKED"));

        // 真机实测的形状：shell 起不来 → 验收没过 + ask 请人修环境。
        let mut acceptance = TaskResult::new("t", TaskStatus::Failed, "");
        acceptance.blocker("ACCEPTANCE_FAILED", "验收未通过：accept-1");
        acceptance.wire = ask();
        apply_worker_ask(&mut acceptance);
        assert_eq!(acceptance.status, TaskStatus::Blocked);

        // 模型真失败不升级：那是「重派可能有用」，不是「等你想」。
        let mut model = TaskResult::new("t", TaskStatus::Failed, "");
        model.blocker("MODEL_SERVER_ERROR", "500");
        model.wire = ask();
        apply_worker_ask(&mut model);
        assert_eq!(model.status, TaskStatus::Failed);
    }

    #[test]
    fn continuation_prompt_keeps_the_original_instruction() {
        let prompt = continuation_prompt("做 A 与 B", 2, "卡死");
        assert!(prompt.starts_with("做 A 与 B"));
        assert!(prompt.contains("第 2 次"));
        assert!(prompt.contains("卡死"));
    }

    fn ended_after(turn_end: Value) -> (AttemptEnd, Projection) {
        let mut projection = Projection::new();
        projection.apply(&serde_json::json!({
            "type": "turn/end", "turn": 1, "reason": turn_end
        }));
        let ended = AttemptEnd::Ran {
            outcome: RunOutcome::TurnEnded,
            termination: ProcessTermination {
                exited: true,
                detail: "自然退出".into(),
                abnormal: false,
                exit_code: Some(0),
            },
            runtime_version: None,
            session_id: "s".into(),
            wait_error: None,
        };
        (ended, projection)
    }

    /// fallback 只接**可重试**的模型失败：限流换一家有意义，额度用尽换一家只是白烧。
    #[test]
    fn only_retryable_model_failures_get_a_fallback_route() {
        let (ended, projection) = ended_after(serde_json::json!({
            "kind": "error", "error": { "message": "rate limited", "status": 429 }
        }));
        assert!(model_fallback_reason(&ended, &projection).is_some());

        let (ended, projection) = ended_after(serde_json::json!({
            "kind": "error", "error": { "message": "Insufficient Balance", "code": "QUOTA", "status": 402 }
        }));
        assert!(model_fallback_reason(&ended, &projection).is_none(), "额度用尽不该换路由");

        // 轮次正常结束（哪怕中途有过重试）不触发 fallback。
        let (ended, projection) = ended_after(serde_json::json!({ "kind": "completed" }));
        assert!(model_fallback_reason(&ended, &projection).is_none());
    }
}
