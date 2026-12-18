//! `saiku model`：把内嵌的模型信息库按调度者要的形状吐出来。
//!
//! 为什么单独一条命令、而不是让 skill 自己读 JSON：
//!
//! - skill 装载在别人家的 agent 里，仓库路径不保证在；模型库编进二进制，
//!   `saiku model ...` 在工人机上也能用。
//! - 推荐逻辑（场景 → fit → effort）必须有**一个**实现，否则调度者各自排序，
//!   「该派什么模型」会重新变成模型自由发挥。
//! - 输出分两种：默认是给人看的紧凑表；`--json` 是给 agent 读的机器格式。
//!   和 `report --wire` 同一个思路：先给一行，需要细节再 `show`。

use std::path::PathBuf;

use saiku_core::error::{SpecError, SpecResult, code};
use saiku_core::models::{ModelCatalog, ModelInfo, Recommendation};
use serde_json::json;

use crate::commands::Flags;

const VALUE_FLAGS: &[&str] = &["--models", "--family", "--need", "--limit"];
const SWITCH_FLAGS: &[&str] = &["--json"];

#[derive(Debug, Default)]
struct NeedFilter {
    vision: bool,
    min_context: Option<u64>,
    min_output: Option<u64>,
}

impl NeedFilter {
    fn parse(items: &[String]) -> SpecResult<Self> {
        let mut filter = Self::default();
        for raw in items {
            let item = raw.trim();
            if item.is_empty() {
                continue;
            }
            match item.split_once('=') {
                None => match item {
                    "vision" => filter.vision = true,
                    other => {
                        return Err(SpecError::new(
                            code::CONFIG_INVALID,
                            format!(
                                "不认识的 need `{other}`；只支持 vision / context=N / output=N"
                            ),
                        ));
                    }
                },
                Some((key, value)) => {
                    let n: u64 = value.trim().parse().map_err(|_| {
                        SpecError::new(code::CONFIG_INVALID, format!("need `{item}` 的数值不合法"))
                    })?;
                    match key.trim() {
                        "context" => filter.min_context = Some(n),
                        "output" => filter.min_output = Some(n),
                        other => {
                            return Err(SpecError::new(
                                code::CONFIG_INVALID,
                                format!(
                                    "不认识的 need `{other}`；只支持 vision / context=N / output=N"
                                ),
                            ));
                        }
                    }
                }
            }
        }
        Ok(filter)
    }

    fn accepts(&self, model: &ModelInfo) -> bool {
        if self.vision && !model.supports_vision() {
            return false;
        }
        if let Some(need) = self.min_context
            && model.context_window.is_none_or(|have| have < need)
        {
            return false;
        }
        if let Some(need) = self.min_output
            && model.max_output.is_none_or(|have| have < need)
        {
            return false;
        }
        true
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.vision {
            parts.push("vision".to_string());
        }
        if let Some(context) = self.min_context {
            parts.push(format!("context={context}"));
        }
        if let Some(output) = self.min_output {
            parts.push(format!("output={output}"));
        }
        parts.join(" ")
    }
}

pub fn cmd_model(argv: &[String]) -> SpecResult<i32> {
    let flags = Flags::parse(argv, VALUE_FLAGS, SWITCH_FLAGS)?;
    let catalog = load_catalog(&flags)?;
    let sub = flags
        .positional
        .first()
        .map(String::as_str)
        .unwrap_or("list");
    match sub {
        "list" | "ls" => {
            let family = flags.one("--family");
            let models: Vec<&ModelInfo> = catalog
                .models
                .iter()
                .filter(|m| family.is_none_or(|f| m.family.eq_ignore_ascii_case(f)))
                .collect();
            if flags.has("--json") {
                print_json(&models)?;
            } else {
                for model in models {
                    println!("{}", model_line(model));
                }
            }
            Ok(0)
        }
        "show" => {
            let query = flags.positional.get(1).ok_or_else(|| {
                SpecError::new(
                    code::CONFIG_INVALID,
                    "用法：saiku model show <id|alias|provider/model>",
                )
            })?;
            let model = catalog.find(query).ok_or_else(|| {
                SpecError::new(
                    code::CONFIG_INVALID,
                    format!("模型库里没有 `{query}`；用 `saiku model list` 看 id，别凭记忆猜"),
                )
            })?;
            if flags.has("--json") {
                print_json(model)?;
            } else {
                print_model(model);
            }
            Ok(0)
        }
        "recommend" | "pick" => {
            let scenario = flags.positional.get(1).map(String::as_str).ok_or_else(|| {
                SpecError::new(
                    code::CONFIG_INVALID,
                    format!(
                        "用法：saiku model recommend <场景>；可用场景：{}",
                        catalog
                            .scenarios
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ),
                )
            })?;
            if !catalog.scenarios.contains_key(scenario) {
                return Err(SpecError::new(
                    code::CONFIG_INVALID,
                    format!(
                        "未知场景 `{scenario}`；可用：{}",
                        catalog
                            .scenarios
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ),
                ));
            }
            let needs = NeedFilter::parse(&flags.all("--need"))?;
            let limit = match flags.one("--limit") {
                Some(raw) => raw.parse::<usize>().map_err(|_| {
                    SpecError::new(
                        code::CONFIG_INVALID,
                        format!("--limit 要正整数，得到 `{raw}`"),
                    )
                })?,
                None => 5,
            };
            if limit == 0 {
                return Err(SpecError::new(code::CONFIG_INVALID, "--limit 至少为 1"));
            }
            let candidates: Vec<Recommendation<'_>> = catalog
                .recommend(scenario, usize::MAX)
                .into_iter()
                .filter(|r| needs.accepts(r.model))
                .take(limit)
                .collect();
            if flags.has("--json") {
                let rows: Vec<_> = candidates
                    .iter()
                    .map(|rec| {
                        json!({
                            "id": rec.model.id,
                            "name": rec.model.name,
                            "status": rec.model.status,
                            "fit": rec.fit.score,
                            "effort": rec.model.effort_for(scenario),
                            "routes": rec.model.route_list(),
                            "note": rec.fit.note,
                            "style": rec.model.style.tone,
                        })
                    })
                    .collect();
                print_json(&json!({
                    "scenario": scenario,
                    "description": catalog.scenarios.get(scenario),
                    "needs": needs.describe(),
                    "candidates": rows,
                }))?;
            } else {
                println!(
                    "scenario={scenario}  {}",
                    catalog.scenarios.get(scenario).cloned().unwrap_or_default()
                );
                if !needs.filter_empty() {
                    println!("needs={}", needs.describe());
                }
                for (index, rec) in candidates.iter().enumerate() {
                    println!(
                        "{}. {}  fit={}  effort={}  routes={}{}",
                        index + 1,
                        rec.model.id,
                        rec.fit.score,
                        rec.model.effort_for(scenario).unwrap_or("—"),
                        if rec.model.routes.is_empty() {
                            "—".to_string()
                        } else {
                            rec.model.route_list().join(",")
                        },
                        rec.fit
                            .note
                            .as_deref()
                            .map(|note| format!("  note={note}"))
                            .unwrap_or_default()
                    );
                }
                if candidates.is_empty() {
                    println!(
                        "没有满足条件的候选；放宽 --need、换场景，或 `saiku model list` 看全部。"
                    );
                }
            }
            Ok(0)
        }
        "scenarios" => {
            if flags.has("--json") {
                print_json(&catalog.scenarios)?;
            } else {
                for (name, description) in &catalog.scenarios {
                    println!("{name}\t{description}");
                }
            }
            Ok(0)
        }
        other => Err(SpecError::new(
            code::CONFIG_INVALID,
            format!("model 不认识 `{other}`；可用：list / show / recommend / scenarios"),
        )),
    }
}

fn load_catalog(flags: &Flags) -> SpecResult<ModelCatalog> {
    let explicit = flags.one("--models").map(PathBuf::from).or_else(|| {
        std::env::var_os("SAIKU_MODELS")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    match explicit {
        Some(path) => ModelCatalog::load(&path),
        None => Ok(ModelCatalog::builtin().clone()),
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> SpecResult<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| SpecError::new(code::CONFIG_INVALID, format!("模型库输出编码失败：{e}")))?;
    println!("{text}");
    Ok(())
}

fn model_line(model: &ModelInfo) -> String {
    let vision = if model.supports_vision() { "yes" } else { "no" };
    let effort = model
        .efforts
        .sweet_spot
        .as_deref()
        .or(model.efforts.default.as_deref())
        .unwrap_or("—");
    let routes = if model.routes.is_empty() {
        "—".to_string()
    } else {
        model.route_list().join(",")
    };
    format!(
        "{}\t{}\tstatus={}\tfamily={}\teffort={}\tvision={}\tctx={}\troutes={}",
        model.id,
        model.name,
        model.status,
        model.family,
        effort,
        vision,
        model
            .context_window
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".into()),
        routes
    )
}

fn print_model(model: &ModelInfo) {
    println!("{}", model.name);
    println!("id={}", model.id);
    println!("status={} family={}", model.status, model.family);
    if let Some(released) = &model.released {
        println!("released={released}");
    }
    println!(
        "context={} max_output={}",
        model
            .context_window
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".into()),
        model
            .max_output
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".into())
    );
    println!(
        "modalities: input={} output={} vision={}",
        model.modalities.input.join(","),
        model.modalities.output.join(","),
        if model.supports_vision() { "yes" } else { "no" }
    );
    println!(
        "effort: supported={} default={} sweet_spot={}",
        if model.efforts.supported.is_empty() {
            "—".into()
        } else {
            model.efforts.supported.join(",")
        },
        model.efforts.default.as_deref().unwrap_or("—"),
        model.efforts.sweet_spot.as_deref().unwrap_or("—")
    );
    for note in &model.efforts.notes {
        println!("  effort-note: {note}");
    }
    if !model.routes.is_empty() {
        println!("routes:");
        for route in &model.routes {
            println!("  {}\t{}", route.route(), route.note);
        }
    }
    if !model.dispatch.fit.is_empty() {
        println!("dispatch:");
        for (scenario, fit) in &model.dispatch.fit {
            println!(
                "  {scenario}\tscore={}\teffort={}{}",
                fit.score,
                fit.effort.as_deref().unwrap_or("—"),
                fit.note
                    .as_deref()
                    .map(|n| format!("\t{n}"))
                    .unwrap_or_default()
            );
        }
        if !model.dispatch.avoid.is_empty() {
            println!("  avoid={}", model.dispatch.avoid.join(","));
        }
    }
    if let Some(tone) = &model.style.tone {
        println!("style.tone={tone}");
    }
    if let Some(verbosity) = &model.style.verbosity {
        println!("style.verbosity={verbosity}");
    }
    for price in &model.pricing {
        println!(
            "price[{}, {}]: input={} cached={} output={} ({} {})",
            price.provider,
            price.currency,
            fmt_number(price.input),
            fmt_number(price.cached_input),
            fmt_number(price.output),
            price.unit,
            price.as_of
        );
        for note in &price.notes {
            println!("  {note}");
        }
    }
    if !model.benchmarks.is_empty() {
        println!("benchmarks:");
        for benchmark in &model.benchmarks {
            println!(
                "  {}={} {}{}{}",
                benchmark.name,
                benchmark.score,
                benchmark.unit,
                benchmark
                    .harness
                    .as_deref()
                    .map(|h| format!(" ({h})"))
                    .unwrap_or_default(),
                benchmark
                    .date
                    .as_deref()
                    .map(|d| format!(" @ {d}"))
                    .unwrap_or_default()
            );
        }
    }
    if !model.notes.is_empty() {
        println!("notes:");
        for note in &model.notes {
            println!("  {note}");
        }
    }
    if !model.sources.is_empty() {
        println!("sources:");
        for source in &model.sources {
            println!(
                "  [{}] {}{}{}",
                source.kind,
                source.title,
                source
                    .url
                    .as_deref()
                    .map(|url| format!(" <{url}>"))
                    .unwrap_or_default(),
                source
                    .date
                    .as_deref()
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default()
            );
        }
    }
}

fn fmt_number(value: Option<f64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
}

impl NeedFilter {
    fn filter_empty(&self) -> bool {
        !self.vision && self.min_context.is_none() && self.min_output.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn need_filter_parses_vision_context_and_output() {
        let filter = NeedFilter::parse(&[
            "vision".into(),
            "context=500000".into(),
            "output=100000".into(),
        ])
        .unwrap();
        assert!(filter.vision);
        assert_eq!(filter.min_context, Some(500_000));
        assert_eq!(filter.min_output, Some(100_000));
        assert_eq!(filter.describe(), "vision context=500000 output=100000");
    }

    #[test]
    fn need_filter_rejects_unknown_keys() {
        let err = NeedFilter::parse(&["audio".into()]).unwrap_err();
        assert!(err.message.contains("不认识"), "{err}");
    }

    #[test]
    fn vision_need_excludes_text_only_models() {
        let catalog = ModelCatalog::builtin();
        let filter = NeedFilter::parse(&["vision".into()]).unwrap();
        assert!(filter.accepts(catalog.find("deepseek/deepseek-v4.1-flash").unwrap()));
        assert!(!filter.accepts(catalog.find("deepseek/deepseek-v4-pro").unwrap()));
        assert!(!filter.accepts(catalog.find("zai/glm-5.3").unwrap()));
    }

    #[test]
    fn context_need_checks_the_declared_window() {
        let catalog = ModelCatalog::builtin();
        let too_big = NeedFilter::parse(&["context=2000000".into()]).unwrap();
        assert!(
            catalog.models.iter().all(|m| !too_big.accepts(m)),
            "本轮目录没有 2M 上下文模型；条件不该凭空通过"
        );
        let fits = NeedFilter::parse(&["context=1000000".into()]).unwrap();
        assert!(fits.accepts(catalog.find("deepseek/deepseek-v4.1-flash").unwrap()));
    }

    #[test]
    fn explicit_catalog_path_is_used_when_given() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.json");
        let minimal = r#"{
            "schema_version": 1,
            "updated": "2026-12-18",
            "scenarios": {"bulk": "走量"},
            "models": [{
                "id": "demo/model",
                "family": "demo",
                "name": "Demo",
                "status": "current",
                "efforts": {"supported": ["high"], "default": "high", "sweet_spot": "high"},
                "dispatch": {"fit": {"bulk": {"score": 5, "effort": "high"}}}
            }]
        }"#;
        std::fs::write(&path, minimal).unwrap();
        let flags = Flags::parse(
            &[
                "recommend".into(),
                "bulk".into(),
                "--models".into(),
                path.display().to_string(),
            ],
            VALUE_FLAGS,
            SWITCH_FLAGS,
        )
        .unwrap();
        let catalog = load_catalog(&flags).unwrap();
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(
            catalog.find("demo/model").unwrap().effort_for("bulk"),
            Some("high")
        );
    }
}
