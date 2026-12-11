//! 工人 → 调度者的紧凑回报（`<saiku:result>` 块）。
//!
//! 为什么不是一段自然语言总结：调度者也是一个模型。它要回答的只有四个问题 ——
//! 做成没有（`ok`）、动了什么（`files`）、拿什么证明（`tests`）、下一步要不要人管
//! （`next` / `risk` / `ask`）。一段「结论段 → 分节 → 还没做的」的报告把这些埋进
//! 几百字里，读的人（模型）要花同等 token 重新解析，还容易被措辞带走 ——
//! 这正是用户 2026-12-11 说的「说人话的能力很差、表达效率极低」。
//!
//! 所以契约是**固定的几个字段 + 一个块**，块外不写正文。块被 Saiku 解析成结构化
//! 字段（`result.wire`），原文仍然整份留在 `final-message.md` 里 —— 人要看细节时
//! 有地方看，但调度者的日常路径不读它。
//!
//! 与「让模型输出 JSON」的常见方案相比，这里只要求**一个**块而不是整条消息都是
//! JSON：模型在 block 之外的推理与工具调用照常，收尾时才收紧形状。强行让整条
//! 消息只能 JSON 会干扰长任务里的工具调用，收益不抵损失。

use serde::{Deserialize, Serialize};

/// 契约块的起始标记。
pub const OPEN: &str = "<saiku:result>";
/// 契约块的结束标记。
pub const CLOSE: &str = "</saiku:result>";

fn default_true() -> bool {
    true
}

/// 工人交回的机器可读结论。
///
/// 所有字段都**短**：`did` ≤ 120 字，数组每项 ≤ 80 字（由 [`sanitize`] 夹紧）。
/// 长内容属于 `final-message.md`，不属于这里。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireReport {
    /// 任务目标是否达成。缺省 true —— 块存在本身表示「我认为做完了」。
    #[serde(default = "default_true")]
    pub ok: bool,
    /// 一句话：做了什么（不是「我完成了任务」这种空话）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub did: String,
    /// 变更文件。约定前缀：`+新增`、`~修改`、`-删除`，如 `~src/parse.rs`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// 验收证据：`<命令>=<退出码>`，如 `cargo test -p parser=0`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<String>,
    /// 建议的下一步（给调度者，不是给用户）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<String>,
    /// 已知风险 / 未验证点。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk: Vec<String>,
    /// 需要调度者决定的事。**非空 = 这次不算完成**，Saiku 会把它当 `blocked` 处理。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<String>,
}

impl WireReport {
    /// 有 `ask` 就不是完成：让模型「问完顺便宣布成功」是这类协议最常见的假成功。
    pub fn needs_decision(&self) -> bool {
        !self.ask.is_empty()
    }

    /// 夹紧长度并去掉换行。`None` 表示这个块不可用（`ok` 与 `did` 都空且没有别的字段）。
    pub fn sanitize(mut self) -> Option<Self> {
        self.did = clip(&self.did, 120);
        self.files = clip_list(self.files, 12, 80);
        self.tests = clip_list(self.tests, 12, 80);
        self.next = clip_list(self.next, 6, 80);
        self.risk = clip_list(self.risk, 6, 80);
        self.ask = clip_list(self.ask, 6, 80);
        if self.did.is_empty()
            && self.files.is_empty()
            && self.tests.is_empty()
            && self.next.is_empty()
            && self.risk.is_empty()
            && self.ask.is_empty()
        {
            return None;
        }
        Some(self)
    }

    /// 字段部分（`did=… files=…`），**不含 OK/NO**。
    ///
    /// 判定词由 Saiku 按终态给（`commands::render_wire`），不由工人自报 ——
    /// 工人说 ok 但交付物缺失时，那一行必须以 `NO` 开头，而不是自相矛盾的
    /// `blocked … | OK`（实测踩过）。
    pub fn to_wire_line(&self) -> String {
        let mut out = String::new();
        if !self.did.is_empty() {
            out.push_str(&format!(" did=\"{}\"", self.did));
        }
        if !self.files.is_empty() {
            out.push_str(&format!(" files={}", self.files.join(",")));
        }
        if !self.tests.is_empty() {
            out.push_str(&format!(" tests={}", self.tests.join(";")));
        }
        if !self.next.is_empty() {
            out.push_str(&format!(" next={}", self.next.join(";")));
        }
        if !self.risk.is_empty() {
            out.push_str(&format!(" risk={}", self.risk.join(";")));
        }
        if !self.ask.is_empty() {
            out.push_str(&format!(" ask={}", self.ask.join(";")));
        }
        out.trim_start().to_string()
    }
}

/// 从工人的最终正文里取出契约块，并返回**去掉块之后**的剩余正文。
///
/// 两条宽容：块里允许 Markdown 代码围栏（模型经常自作主张包一层），
/// 也允许块外还有文字 —— 后者进 `remainder`，摘要路径还能用。
pub fn extract(text: &str) -> (Option<WireReport>, String) {
    let Some(start) = text.find(OPEN) else {
        return (None, text.to_string());
    };
    let after = &text[start + OPEN.len()..];
    let Some(end) = after.find(CLOSE) else {
        // 有开始没结束：当成**不可用**，而不是把剩下半条正文当 JSON 猜。
        return (None, text.to_string());
    };
    let body = &after[..end];
    let report = parse_block(body);
    let remainder = format!("{}{}", &text[..start], &after[end + CLOSE.len()..]);
    (report, remainder)
}

fn parse_block(body: &str) -> Option<WireReport> {
    let body = body.trim();
    // 去掉模型爱加的 ```json 围栏。
    let body = body
        .strip_prefix("```json")
        .or_else(|| body.strip_prefix("```"))
        .unwrap_or(body);
    let body = body.strip_suffix("```").unwrap_or(body).trim();
    let parsed: WireReport = serde_json::from_str(body).ok()?;
    parsed.sanitize()
}

fn clip(text: &str, max: usize) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut out: String = one_line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clip_list(items: Vec<String>, max_items: usize, max_chars: usize) -> Vec<String> {
    items
        .into_iter()
        .map(|s| clip(&s, max_chars))
        .filter(|s| !s.is_empty())
        .take(max_items)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_block_and_keeps_the_rest() {
        let text = "先说一句废话。\n<saiku:result>{\"ok\":true,\"did\":\"修好筛选\",\"files\":[\"~src/a.rs\"],\"tests\":[\"cargo test=0\"]}</saiku:result>\n尾巴";
        let (report, rest) = extract(text);
        let report = report.expect("块要能解析");
        assert!(report.ok && !report.needs_decision());
        assert_eq!(report.did, "修好筛选");
        assert_eq!(report.files, vec!["~src/a.rs"]);
        assert!(rest.contains("先说一句废话"));
        assert!(!rest.contains("saiku:result"));
    }

    #[test]
    fn accepts_a_fenced_json_block() {
        let (report, _) = extract("<saiku:result>```json\n{\"did\":\"x\"}\n```</saiku:result>");
        assert_eq!(report.unwrap().did, "x");
    }

    #[test]
    fn a_missing_or_broken_block_is_none_not_a_guess() {
        assert!(extract("普通的一段总结").0.is_none());
        assert!(extract("<saiku:result>{\"did\":").0.is_none());
        assert!(extract("<saiku:result>{\"nope\":1}</saiku:result>").0.is_none());
    }

    #[test]
    fn ask_makes_it_not_ok() {
        let r = WireReport { ok: true, ask: vec!["要不要删旧表".into()], ..Default::default() };
        assert!(r.needs_decision());
    }

    #[test]
    fn wire_line_is_compact_and_single_line() {
        let r = WireReport {
            ok: true,
            did: "修好筛选\n并补测试".into(),
            files: vec!["~src/a.rs".into(), "+tests/a.rs".into()],
            tests: vec!["cargo test=0".into()],
            ..Default::default()
        }
        .sanitize()
        .unwrap();
        let line = r.to_wire_line();
        assert!(!line.contains('\n'));
        assert!(line.starts_with("did=\"修好筛选 并补测试\""), "{line}");
        assert!(line.len() < 200, "{line}");
    }

    #[test]
    fn empty_blocks_are_rejected() {
        let r: WireReport = serde_json::from_str("{\"ok\":true}").unwrap();
        assert!(r.sanitize().is_none());
    }
}
