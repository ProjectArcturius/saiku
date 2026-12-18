//! 模型信息库：价目、能力、benchmark 与派工场景的甜点区。
//!
//! 这份数据的用途只有一个：让调度者（skill）在派工时**按场景选模型与 effort**，
//! 而不是把「上次用顺手的那条路由」无限复用到所有任务上。所以它刻意分成三层：
//!
//! 1. **事实**：上下文、模态、价目、benchmark（每条都带来源与日期）；
//! 2. **经验**：`dispatch.fit` 与 `efforts.by_scenario`，可以写「用户经验」；
//! 3. **决策**：`recommend(scenario)` 只按 `dispatch.fit.score` 排序，不做黑箱打分。
//!
//! benchmark 与价目会过期，所以每条都带 `as_of` / `date` / `source`。这只说明
//! 「当时谁这么报」，不假装是 Saiku 自己复现过的结果。用户经验单独标
//! `kind = "user-experience"`，与厂商数据分开，免得以后把体感当实测。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::error::{SpecError, SpecResult, code};

pub const MODELS_SCHEMA_VERSION: u32 = 1;

/// 内嵌目录。安装后的 `saiku` 不能依赖仓库路径，所以数据编进二进制；
/// 需要临时覆盖时用 `SAIKU_MODELS` / `--models` 指向另一份 JSON。
const BUILTIN: &str = include_str!("../../../models/catalog.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalog {
    pub schema_version: u32,
    pub updated: String,
    /// 场景名 → 给调度者看的一句话。`dispatch.fit` 的键必须在这里登记。
    #[serde(default)]
    pub scenarios: BTreeMap<String, String>,
    #[serde(default)]
    pub notes: Vec<String>,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInfo {
    /// 规范 id，写作 `<family>/<model>`。它与真实路由分开：同一模型可能经
    /// `deepseek` 官方或 `opencode-go` 网关。
    pub id: String,
    pub family: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// `current` / `preview` / `legacy` / `retired`。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u64>,
    #[serde(default)]
    pub modalities: Modalities,
    #[serde(default)]
    pub efforts: Efforts,
    #[serde(default)]
    pub pricing: Vec<PriceOffer>,
    #[serde(default)]
    pub benchmarks: Vec<Benchmark>,
    /// 可用路由（`<provider>/<model>`），由本机 `saiku.json` 决定哪一个能用。
    #[serde(default)]
    pub routes: Vec<ModelRoute>,
    #[serde(default)]
    pub dispatch: DispatchProfile,
    #[serde(default)]
    pub style: StyleProfile,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modalities {
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub output: Vec<String>,
}

impl Modalities {
    /// 「能不能读图」是派工时的硬约束（`--need vision`）。视频也算视觉输入。
    pub fn supports_vision(&self) -> bool {
        self.input
            .iter()
            .any(|m| matches!(m.as_str(), "image" | "video"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Efforts {
    #[serde(default)]
    pub supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// 综合成本/质量后**最常推荐**的那一档。和 `default` 分开：厂商默认不一定是甜点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweet_spot: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    /// 按 effort 记：适合什么、别用来做什么。
    #[serde(default)]
    pub by_effort: BTreeMap<String, EffortNote>,
    /// 同一模型在不同场景下推荐的 effort。用户问的「不同情况下是否不同性能」
    /// 就落在这里。
    #[serde(default)]
    pub by_scenario: BTreeMap<String, ScenarioEffort>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffortNote {
    #[serde(default)]
    pub best_for: Vec<String>,
    #[serde(default)]
    pub avoid_for: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioEffort {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceOffer {
    pub provider: String,
    pub currency: String,
    /// 当前只有 `per_1m_tokens`；留着字段是为了将来出现按次/按页计费时不改结构。
    #[serde(default = "default_price_unit")]
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    pub as_of: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

fn default_price_unit() -> String {
    "per_1m_tokens".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Benchmark {
    pub name: String,
    pub score: f64,
    /// `%` / `points` / `elo`。有 harness 信息时必须写，否则不同 harness 的数会被混着比。
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoute {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub note: String,
}

impl ModelRoute {
    pub fn route(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchProfile {
    /// 场景 → 适配度（1–5）。只做同一场景内的排序，不做跨场景总榜。
    #[serde(default)]
    pub fit: BTreeMap<String, ScenarioFit>,
    #[serde(default)]
    pub avoid: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioFit {
    /// 1–5。5 = 该场景的首选；1 = 有更明显更好的选择。
    pub score: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// `official` / `third-party` / `user-experience`。
    #[serde(default)]
    pub kind: String,
}

/// 一个推荐结果。保留对模型与 fit 的引用，调用方不再 clone 整条。
#[derive(Debug, Clone, Copy)]
pub struct Recommendation<'a> {
    pub model: &'a ModelInfo,
    pub fit: &'a ScenarioFit,
}

impl ModelCatalog {
    /// 编译进二进制的那一份。
    pub fn builtin() -> &'static Self {
        static CATALOG: OnceLock<ModelCatalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            let catalog: ModelCatalog =
                serde_json::from_str(BUILTIN).expect("内嵌的 models/catalog.json 必须是合法 JSON");
            catalog
                .validate()
                .expect("内嵌的 models/catalog.json 必须通过校验");
            catalog
        })
    }

    pub fn load(path: &Path) -> SpecResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            SpecError::new(
                code::CONFIG_UNREADABLE,
                format!("读模型库 {} 失败：{e}", path.display()),
            )
        })?;
        let catalog: Self = serde_json::from_str(&raw).map_err(|e| {
            SpecError::new(
                code::CONFIG_INVALID,
                format!("{} 不是合法的模型库：{e}", path.display()),
            )
        })?;
        catalog.validate()?;
        Ok(catalog)
    }

    pub fn validate(&self) -> SpecResult<()> {
        if self.schema_version != MODELS_SCHEMA_VERSION {
            return Err(SpecError::new(
                code::CONFIG_INVALID,
                format!(
                    "模型库 schema_version={}，本构建只认 {MODELS_SCHEMA_VERSION}",
                    self.schema_version
                ),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for model in &self.models {
            if !seen.insert(model.id.as_str()) {
                return Err(SpecError::new(
                    code::CONFIG_INVALID,
                    format!("模型库里有重复 id `{}`", model.id),
                ));
            }
            if !matches!(
                model.status.as_str(),
                "current" | "preview" | "legacy" | "retired"
            ) {
                return Err(SpecError::new(
                    code::CONFIG_INVALID,
                    format!("模型 `{}` 的 status `{}` 不认识", model.id, model.status),
                ));
            }
            if model.efforts.supported.is_empty() {
                if model.efforts.default.is_some() || model.efforts.sweet_spot.is_some() {
                    return Err(SpecError::new(
                        code::CONFIG_INVALID,
                        format!(
                            "模型 `{}` 没有可调 effort，却写了 default/sweet_spot",
                            model.id
                        ),
                    ));
                }
            } else {
                for (slot, value) in [
                    ("default", model.efforts.default.as_deref()),
                    ("sweet_spot", model.efforts.sweet_spot.as_deref()),
                ] {
                    if let Some(value) = value
                        && !model.efforts.supported.iter().any(|e| e == value)
                    {
                        return Err(SpecError::new(
                            code::CONFIG_INVALID,
                            format!(
                                "模型 `{}` 的 effort {slot} `{value}` 不在 supported 里",
                                model.id
                            ),
                        ));
                    }
                }
                for effort in model.efforts.by_effort.keys() {
                    if !model.efforts.supported.iter().any(|e| e == effort) {
                        return Err(SpecError::new(
                            code::CONFIG_INVALID,
                            format!(
                                "模型 `{}` 的 by_effort `{effort}` 不在 supported 里",
                                model.id
                            ),
                        ));
                    }
                }
                for (scenario, guidance) in &model.efforts.by_scenario {
                    if !self.scenarios.contains_key(scenario) {
                        return Err(SpecError::new(
                            code::CONFIG_INVALID,
                            format!(
                                "模型 `{}` 的 by_scenario `{scenario}` 没在顶层 scenarios 登记",
                                model.id
                            ),
                        ));
                    }
                    if let Some(effort) = guidance.effort.as_deref()
                        && !model.efforts.supported.iter().any(|e| e == effort)
                    {
                        return Err(SpecError::new(
                            code::CONFIG_INVALID,
                            format!(
                                "模型 `{}` 在 {scenario} 场景推荐了不支持的 effort `{effort}`",
                                model.id
                            ),
                        ));
                    }
                }
            }
            for scenario in model.dispatch.fit.keys() {
                if !self.scenarios.contains_key(scenario) {
                    return Err(SpecError::new(
                        code::CONFIG_INVALID,
                        format!(
                            "模型 `{}` 的 dispatch.fit `{scenario}` 没在顶层 scenarios 登记",
                            model.id
                        ),
                    ));
                }
            }
            for (scenario, fit) in &model.dispatch.fit {
                if !(1..=5).contains(&fit.score) {
                    return Err(SpecError::new(
                        code::CONFIG_INVALID,
                        format!(
                            "模型 `{}` 在 {scenario} 的 dispatch.fit.score={}；只允许 1–5",
                            model.id, fit.score
                        ),
                    ));
                }
                if let Some(effort) = fit.effort.as_deref()
                    && !model.efforts.supported.iter().any(|e| e == effort)
                {
                    return Err(SpecError::new(
                        code::CONFIG_INVALID,
                        format!(
                            "模型 `{}` 在 {scenario} 推荐了不支持的 effort `{effort}`",
                            model.id
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 按 id、别名、显示名或 `provider/model` 查。大小写不敏感。
    pub fn find(&self, query: &str) -> Option<&ModelInfo> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        self.models.iter().find(|m| {
            m.id.eq_ignore_ascii_case(q)
                || m.name.eq_ignore_ascii_case(q)
                || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(q))
                || m.routes.iter().any(|r| r.route().eq_ignore_ascii_case(q))
        })
    }

    /// 场景内的候选；默认跳过 `legacy` / `retired`，避免把「官方准备下线」的模型
    /// 又推荐给新任务。要查它们用 `list` / `show`。
    pub fn recommend(&self, scenario: &str, limit: usize) -> Vec<Recommendation<'_>> {
        let mut rows: Vec<_> = self
            .models
            .iter()
            .filter(|m| matches!(m.status.as_str(), "current" | "preview"))
            .filter_map(|m| {
                m.dispatch
                    .fit
                    .get(scenario)
                    .map(|fit| Recommendation { model: m, fit })
            })
            .collect();
        rows.sort_by(|a, b| {
            b.fit
                .score
                .cmp(&a.fit.score)
                .then_with(|| a.model.name.cmp(&b.model.name))
        });
        rows.truncate(limit);
        rows
    }
}

impl ModelInfo {
    pub fn supports_effort(&self, effort: &str) -> bool {
        self.efforts.supported.iter().any(|e| e == effort)
    }

    pub fn supports_vision(&self) -> bool {
        self.modalities.supports_vision()
    }

    /// `dispatch.fit` 里的推荐 effort，缺席时退回模型默认，再缺席就是 None。
    pub fn effort_for(&self, scenario: &str) -> Option<&str> {
        self.dispatch
            .fit
            .get(scenario)
            .and_then(|fit| fit.effort.as_deref())
            .or(self.efforts.sweet_spot.as_deref())
            .or(self.efforts.default.as_deref())
    }

    pub fn route_list(&self) -> Vec<String> {
        self.routes.iter().map(ModelRoute::route).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_parses_and_validates() {
        let catalog = ModelCatalog::builtin();
        assert_eq!(catalog.schema_version, MODELS_SCHEMA_VERSION);
        assert!(catalog.find("deepseek-v4.1-flash").is_some());
        assert!(catalog.find("deepseek/deepseek-flash").is_some());
        assert!(catalog.find("opencode-go/deepseek-v4.1-flash").is_some());
        assert!(
            catalog
                .find("deepseek/deepseek-v4.1-flash")
                .unwrap()
                .supports_vision()
        );
    }

    #[test]
    fn recommendations_are_scenario_specific_and_exclude_legacy() {
        let catalog = ModelCatalog::builtin();
        let bulk = catalog.recommend("bulk", 5);
        assert!(!bulk.is_empty());
        assert_eq!(bulk[0].model.id, "deepseek/deepseek-v4.1-flash");
        assert_eq!(bulk[0].model.effort_for("bulk"), Some("high"));
        assert!(bulk.iter().all(|r| r.model.status != "legacy"));
        assert!(bulk.iter().all(|r| r.fit.score >= 1));

        let hard = catalog.recommend("hard", 3);
        assert!(!hard.is_empty());
        assert_ne!(hard[0].model.id, "deepseek/deepseek-v4.1-flash");
    }

    #[test]
    fn vision_filter_is_data_driven() {
        let catalog = ModelCatalog::builtin();
        let deepseek = catalog.find("deepseek/deepseek-v4.1-flash").unwrap();
        let pro = catalog.find("deepseek/deepseek-v4-pro").unwrap();
        assert!(deepseek.supports_vision());
        assert!(!pro.supports_vision());
    }

    #[test]
    fn user_experience_is_kept_as_a_source() {
        let catalog = ModelCatalog::builtin();
        let model = catalog.find("deepseek/deepseek-v4.1-flash").unwrap();
        assert!(model.sources.iter().any(|s| s.kind == "user-experience"));
        assert!(model.style.tone.as_deref().unwrap_or("").contains("不好听"));
    }

    #[test]
    fn legacy_model_still_has_a_default_effort_but_is_not_recommended() {
        let catalog = ModelCatalog::builtin();
        let pro = catalog.find("deepseek/deepseek-v4-pro").unwrap();
        assert_eq!(pro.status, "legacy");
        assert!(
            catalog
                .recommend("coding", 99)
                .iter()
                .all(|r| r.model.id != pro.id)
        );
    }
}
