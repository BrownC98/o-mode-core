use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Datelike, FixedOffset, Utc};
use omode_common::{CrossViewResponse, Doc, RuntimeAgent};
use serde_json::{Map, Value, json};

use crate::db::HubError;
use crate::server::AppState;

use super::{
    SelectOption, Tone, UiContext, UiNode, act_client, act_server, act_set, badge_node,
    empty_card, hms_time, hstack, pct_encode_query, rel_time, short_agent, short_doc_label,
    text_node, vstack,
};

fn filter_chip(label: &str, pressed: bool, action: super::UiAction) -> UiNode {
    UiNode::Button {
        key: None,
        label: label.to_string(),
        variant: Some("chip".to_string()),
        size: Some("sm".to_string()),
        pressed,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action,
    }
}

fn filter_chip_badged(
    label: &str,
    badge: Option<String>,
    tone: Option<Tone>,
    pressed: bool,
    action: super::UiAction,
) -> UiNode {
    UiNode::Button {
        key: None,
        label: label.to_string(),
        variant: Some("chip".to_string()),
        size: Some("sm".to_string()),
        pressed,
        disabled: false,
        write_gated: false,
        badge,
        tone,
        action,
    }
}

fn extract_opt_labels(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|o| {
                    if let Some(s) = o.as_str() {
                        s.to_string()
                    } else {
                        o.get("label")
                            .or_else(|| o.get("text"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| o.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn build_questions_tab(
    state: &AppState,
    ctx: &UiContext,
) -> Result<UiNode, HubError> {
    let q_filter = ctx.str_val("q_filter", "open");
    let q_issue = ctx.str_val("q_issue", "");
    let q_search = ctx.str_val("q_search", "");
    let q_low = q_search.trim().to_ascii_lowercase();

    let all = state.db.list_questions(None).await?.items;
    let open_total = all.iter().filter(|q| q.status == "open").count();
    let answered_total = all.iter().filter(|q| q.status != "open").count();

    let status_pool: Vec<_> = all
        .iter()
        .filter(|item| match q_filter.as_str() {
            "open" => item.status == "open",
            "answered" => item.status != "open",
            _ => true,
        })
        .collect();

    let distinct_issues: BTreeSet<i64> = status_pool.iter().filter_map(|q| q.issue).collect();

    let filtered: Vec<_> = status_pool
        .into_iter()
        .filter(|item| {
            if !q_issue.is_empty() && item.issue.map(|n| n.to_string()).as_deref() != Some(q_issue.as_str()) {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "Q{} #{} {} {}",
                item.id,
                item.issue.map(|n| n.to_string()).unwrap_or_default(),
                item.text,
                item.from.as_deref().unwrap_or("")
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    let mut row1_chips = vec![
        filter_chip_badged(
            "답 기다림",
            (open_total > 0).then(|| open_total.to_string()),
            (open_total > 0).then_some(Tone::Warn),
            q_filter == "open",
            act_set("q_filter", json!("open")),
        ),
        filter_chip_badged(
            "보낸 답",
            (answered_total > 0).then(|| answered_total.to_string()),
            None,
            q_filter == "answered",
            act_set("q_filter", json!("answered")),
        ),
    ];
    if distinct_issues.len() >= 2 {
        row1_chips.push(filter_chip(
            "이슈 전체",
            q_issue.is_empty(),
            act_set("q_issue", json!("")),
        ));
        for iss_id in &distinct_issues {
            let s = iss_id.to_string();
            row1_chips.push(filter_chip(
                &format!("#{iss_id}"),
                q_issue == s,
                act_set("q_issue", json!(s)),
            ));
        }
    }

    let toolbar = vstack(
        "xs",
        vec![
            hstack("xs", true, row1_chips),
            UiNode::Input {
                key: "q_search".to_string(),
                label: None,
                value: q_search,
                placeholder: Some("질문 · 번호 · 발신자 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("q_search", json!("$value"))),
                on_submit: None,
            },
        ],
    );

    let cards: Vec<UiNode> = if filtered.is_empty() {
        let msg = if q_filter == "open" && open_total == 0 {
            "답을 기다리는 질문이 없습니다."
        } else {
            "표시할 질문이 없습니다."
        };
        vec![empty_card(msg, None, None)]
    } else {
        filtered
            .into_iter()
            .take(30)
            .map(|item| {
                let is_open = item.status == "open";
                let mut meta_nodes =
                    vec![badge_node(format!("Q{}", item.id), Some(Tone::Accent), true)];
                if let Some(iss) = item.issue {
                    let lbl = match item.todo {
                        Some(td) => format!("#{iss} · T{td}"),
                        None => format!("#{iss}"),
                    };
                    meta_nodes.push(badge_node(lbl, None, true));
                }
                if let Some(ref doc) = item.doc
                    && !doc.trim().is_empty()
                {
                    let doc_label = short_doc_label(doc);
                    meta_nodes.push(UiNode::Button {
                        key: None,
                        label: format!("{doc_label} 열기 ↗"),
                        variant: Some("chip".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: false,
                        write_gated: false,
                        badge: None,
                        tone: Some(Tone::Info),
                        action: act_client(
                            "open_url",
                            json!({
                                "url": format!("/doc?p={}", pct_encode_query(doc)),
                                "path": doc,
                                "doc_id": doc_label
                            }),
                        ),
                    });
                }
                if let Some(ref from_uri) = item.from
                    && !from_uri.trim().is_empty()
                {
                    meta_nodes.push(UiNode::Button {
                        key: None,
                        label: short_agent(Some(from_uri)),
                        variant: Some("chip".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: false,
                        write_gated: false,
                        badge: None,
                        tone: Some(Tone::Info),
                        action: act_client("focus_agent", json!({ "uri": from_uri })),
                    });
                }
                meta_nodes.push(text_node(
                    rel_time(Some(&item.created)),
                    Some("muted"),
                    Some(Tone::Muted),
                ));

                let mut children = vec![
                    hstack("xs", true, meta_nodes),
                    UiNode::Text {
                        key: None,
                        text: item.text.clone(),
                        variant: Some("heading".to_string()),
                        tone: None,
                        bold: true,
                        clamp: None,
                        pre: false,
                    },
                ];

                if is_open {
                    let parts_arr = item
                        .parts
                        .as_ref()
                        .and_then(Value::as_array)
                        .filter(|a| !a.is_empty());

                    let txt_key = format!("q_txt_{}", item.id);
                    let mut collect_keys = vec![txt_key.clone()];
                    let action_payload = if let Some(parts) = parts_arr {
                        let mut parts_payload = Map::new();
                        for (idx, part) in parts.iter().enumerate() {
                            let pid = part
                                .get("id")
                                .or_else(|| part.get("key"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("p{}", idx + 1));
                            let p_text = part
                                .get("text")
                                .or_else(|| part.get("title"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let p_opts = extract_opt_labels(part.get("opts"));
                            let p_rec = part.get("rec").and_then(Value::as_i64);
                            let p_choice_key = format!("qpart:{}:{pid}", item.id);
                            let p_chosen = ctx
                                .i64_val(&p_choice_key)
                                .or(p_rec)
                                .or_else(|| (!p_opts.is_empty()).then_some(1));
                            if let Some(c) = p_chosen {
                                parts_payload.insert(pid.clone(), json!(c));
                            }
                            let mut part_children = vec![hstack(
                                "xs",
                                true,
                                vec![
                                    badge_node(pid.clone(), Some(Tone::Muted), true),
                                    text_node(p_text, Some("body"), None),
                                ],
                            )];
                            if !p_opts.is_empty() {
                                let opt_btns: Vec<UiNode> = p_opts
                                    .iter()
                                    .enumerate()
                                    .map(|(oi, lbl)| {
                                        let n = (oi + 1) as i64;
                                        UiNode::Button {
                                            key: None,
                                            label: format!("{n}. {lbl}"),
                                            variant: Some("chip".to_string()),
                                            size: Some("sm".to_string()),
                                            pressed: p_chosen == Some(n),
                                            disabled: false,
                                            write_gated: false,
                                            badge: (p_rec == Some(n)).then(|| "권장".to_string()),
                                            tone: (p_rec == Some(n)).then_some(Tone::Accent),
                                            action: act_set(&p_choice_key, json!(n)),
                                        }
                                    })
                                    .collect();
                                part_children.push(hstack("xs", true, opt_btns));
                            }
                            let p_txt_key = format!("q_ptxt_{}_{pid}", item.id);
                            collect_keys.push(p_txt_key.clone());
                            part_children.push(UiNode::Input {
                                key: p_txt_key,
                                label: None,
                                value: String::new(),
                                placeholder: Some(format!("{pid} 직접 입력 (선택)")),
                                input_type: Some("text".to_string()),
                                mono: false,
                                disabled: !ctx.can_write,
                                on_change: None,
                                on_submit: None,
                            });
                            children.push(UiNode::Stack {
                                key: None,
                                dir: "v".to_string(),
                                gap: Some("xs".to_string()),
                                wrap: false,
                                align: None,
                                justify: None,
                                pad: Some("sm".to_string()),
                                tone: Some(Tone::Muted),
                                indent: None,
                                children: part_children,
                            });
                        }
                        json!({ "id": item.id, "parts": Value::Object(parts_payload) })
                    } else {
                        let opts = extract_opt_labels(item.opts.as_ref());
                        let choice_key = format!("qchoice:{}", item.id);
                        let chosen = ctx
                            .i64_val(&choice_key)
                            .or(item.rec)
                            .or_else(|| (!opts.is_empty()).then_some(1));
                        if !opts.is_empty() {
                            let opt_btns: Vec<UiNode> = opts
                                .iter()
                                .enumerate()
                                .map(|(idx, lbl)| {
                                    let n = (idx + 1) as i64;
                                    UiNode::Button {
                                        key: None,
                                        label: format!("{n}. {lbl}"),
                                        variant: Some("chip".to_string()),
                                        size: Some("md".to_string()),
                                        pressed: chosen == Some(n),
                                        disabled: false,
                                        write_gated: false,
                                        badge: (item.rec == Some(n)).then(|| "권장".to_string()),
                                        tone: (item.rec == Some(n)).then_some(Tone::Accent),
                                        action: act_set(&choice_key, json!(n)),
                                    }
                                })
                                .collect();
                            children.push(vstack("xs", opt_btns));
                        }
                        json!({ "id": item.id, "choice": chosen })
                    };

                    children.push(UiNode::Textarea {
                        key: txt_key,
                        label: None,
                        value: String::new(),
                        placeholder: Some("직접 입력하거나 추가 메모를 적으세요".to_string()),
                        rows: Some(2),
                        mono: false,
                        disabled: !ctx.can_write,
                    });

                    let mut action_row = vec![UiNode::Button {
                        key: Some(format!("qsend:{}", item.id)),
                        label: "답 보내기".to_string(),
                        variant: Some("primary".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: !ctx.can_write,
                        write_gated: true,
                        badge: None,
                        tone: None,
                        action: act_server("answer_question", action_payload, collect_keys, None),
                    }];
                    if let Some(ref from_uri) = item.from
                        && !from_uri.trim().is_empty()
                    {
                        action_row.push(UiNode::Button {
                            key: None,
                            label: "터미널 보기".to_string(),
                            variant: Some("ghost".to_string()),
                            size: Some("sm".to_string()),
                            pressed: false,
                            disabled: false,
                            write_gated: false,
                            badge: None,
                            tone: Some(Tone::Info),
                            action: act_client("focus_agent", json!({ "uri": from_uri })),
                        });
                    }
                    children.push(hstack("sm", true, action_row));
                } else {
                    let ans_text = item
                        .answer
                        .as_ref()
                        .map(|a| {
                            a.get("label")
                                .or_else(|| a.get("text"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| {
                                    a.get("choice").and_then(Value::as_i64).map(|c| format!("{c}번"))
                                })
                                .unwrap_or_else(|| a.to_string())
                        })
                        .unwrap_or_default();
                    let answered_at = item
                        .answered
                        .as_deref()
                        .map(|ts| format!(" · {}", rel_time(Some(ts))))
                        .unwrap_or_default();
                    children.push(text_node(
                        format!("답변 완료: {ans_text}{answered_at}"),
                        Some("muted"),
                        Some(Tone::Ok),
                    ));
                }

                UiNode::Card {
                    key: Some(format!("qcard:{}", item.id)),
                    title: None,
                    subtitle: None,
                    badge: None,
                    badge_tone: None,
                    tone: if is_open { None } else { Some(Tone::Muted) },
                    header_extra: vec![],
                    children,
                }
            })
            .collect()
    };

    Ok(UiNode::Stack {
        key: Some("panel_questions".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![toolbar, vstack("sm", cards)],
    })
}

// =========================================================================
// 관계 tab (agents / rel) — MOCK-002 v7 "나무 안의 위치 상자"
// =========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentState {
    Blocked,
    Done,
    Working,
    Idle,
}

impl AgentState {
    fn from_agent(a: &RuntimeAgent) -> Self {
        let raw = a
            .status
            .as_deref()
            .or_else(|| {
                a.meta
                    .as_ref()
                    .and_then(|m| m.get("state"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("idle")
            .trim()
            .to_ascii_lowercase();
        match raw.as_str() {
            "blocked" | "waiting" | "ask" | "error" | "errored" | "failed" | "crashed" => {
                Self::Blocked
            }
            "done" | "completed" | "finished" => Self::Done,
            "active" | "working" | "running" | "busy" => Self::Working,
            _ => Self::Idle,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Working => "working",
            Self::Idle => "idle",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Blocked => "막힘",
            Self::Done => "끝남",
            Self::Working => "작업 중",
            Self::Idle => "쉼",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::Blocked => Tone::Bad,
            Self::Done => Tone::Ok,
            Self::Working => Tone::Warn,
            Self::Idle => Tone::Muted,
        }
    }

    fn sort_rank(self) -> u8 {
        match self {
            Self::Blocked => 0,
            Self::Working => 1,
            Self::Done => 2,
            Self::Idle => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LocKey {
    host_id: String,
    workspace: String,
    worktree: String,
}

#[derive(Debug, Clone)]
struct AgentLoc {
    key: LocKey,
    host_label: String,
    host_glyph: &'static str,
    derived_from: Option<String>,
}

fn is_opaque_id(s: &str) -> bool {
    let t = s.trim();
    if t.len() >= 20 && t.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return true;
    }
    if let Some(rest) = t.strip_prefix("sp")
        && rest.len() >= 16
        && rest.chars().all(|c| c.is_ascii_hexdigit())
    {
        return true;
    }
    false
}

fn clean_path_tail(raw: &str) -> (String, Option<String>) {
    let norm = raw.replace('\\', "/");
    let norm = norm.trim_end_matches('/');
    if norm.is_empty() || norm == "~" {
        return (String::new(), None);
    }
    if let Some((before, after)) = norm.split_once("/worktrees/") {
        let ws = before
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let wt = after
            .split('/')
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        return (ws, (!wt.is_empty()).then_some(wt));
    }
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() <= 2 && segs.first().is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "users" | "home")) {
        return (String::new(), None);
    }
    if segs.len() == 3
        && segs[0].ends_with(':')
        && matches!(segs[1].to_ascii_lowercase().as_str(), "users" | "home")
    {
        return (String::new(), None);
    }
    let tail = segs.last().copied().unwrap_or("");
    if tail.is_empty() || tail == "~" || tail.len() > 36 {
        (String::new(), None)
    } else {
        (tail.to_string(), None)
    }
}

fn extract_agent_loc(a: &RuntimeAgent) -> AgentLoc {
    let meta = a.meta.as_ref().and_then(Value::as_object);
    let addr = a
        .address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| short_agent(Some(&a.uri)));

    // 1. Host
    let (host_id, host_label, host_glyph) = if let Some(hval) = meta.and_then(|m| m.get("host")) {
        if let Some(obj) = hval.as_object() {
            let id = obj
                .get("id")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("local")
                .trim()
                .to_string();
            let label = obj
                .get("label")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if id.eq_ignore_ascii_case("local") {
                        "This computer".to_string()
                    } else {
                        id.clone()
                    }
                });
            let is_remote = obj
                .get("kind")
                .and_then(Value::as_str)
                .map(|k| !k.eq_ignore_ascii_case("local"))
                .unwrap_or(!id.eq_ignore_ascii_case("local"));
            (id, label, if is_remote { "▤" } else { "▭" })
        } else if let Some(s) = hval.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let is_local = s.eq_ignore_ascii_case("local") || s.eq_ignore_ascii_case("this computer");
            (
                if is_local { "local".to_string() } else { s.to_string() },
                if is_local { "This computer".to_string() } else { s.to_string() },
                if is_local { "▭" } else { "▤" },
            )
        } else {
            ("local".to_string(), "This computer".to_string(), "▭")
        }
    } else if let Some((prefix, _)) = addr.split_once('/') {
        let p = prefix.trim();
        if p.is_empty() || p.eq_ignore_ascii_case("local") {
            ("local".to_string(), "This computer".to_string(), "▭")
        } else {
            (p.to_string(), p.to_string(), "▤")
        }
    } else {
        ("local".to_string(), "This computer".to_string(), "▭")
    };

    // 2. Workspace + Worktree
    let (proj_ws, proj_wt) = a
        .project
        .as_deref()
        .map(clean_path_tail)
        .unwrap_or_default();

    let mut workspace = String::new();
    if let Some(ws_val) = meta.and_then(|m| m.get("workspace")) {
        if let Some(s) = ws_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            workspace = s.to_string();
        } else if let Some(obj) = ws_val.as_object()
            && let Some(s) = obj
                .get("name")
                .or_else(|| obj.get("label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            workspace = s.to_string();
        }
    }
    if workspace.is_empty()
        && let Some(w) = meta
            .and_then(|m| m.get("where"))
            .and_then(Value::as_str)
            .and_then(|s| s.split('/').next())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "~" && s.len() <= 36)
    {
        workspace = w.to_string();
    }
    if workspace.is_empty()
        && let Some(sp) = meta
            .and_then(|m| m.get("space"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "~" && s.len() <= 36 && !is_opaque_id(s))
    {
        workspace = sp.to_string();
    }
    if workspace.is_empty() {
        workspace = proj_ws;
    }

    let mut worktree = String::new();
    let mut derived_from: Option<String> = None;
    if let Some(wt_val) = meta.and_then(|m| m.get("worktree")) {
        if let Some(obj) = wt_val.as_object() {
            if let Some(s) = obj
                .get("name")
                .or_else(|| obj.get("branch"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                worktree = s.to_string();
            }
            let linked = obj.get("linked").and_then(Value::as_bool).unwrap_or(false);
            let base = obj
                .get("base")
                .or_else(|| obj.get("from"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if linked || base.is_some() {
                derived_from = Some(base.unwrap_or_else(|| "main".to_string()));
            }
        } else if let Some(s) = wt_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            worktree = s.to_string();
        }
    }
    if worktree.is_empty()
        && let Some(wt) = proj_wt
    {
        worktree = wt;
        if derived_from.is_none() {
            derived_from = Some("main".to_string());
        }
    }
    if worktree.is_empty()
        && let Some(br) = meta
            .and_then(|m| m.get("branch"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != workspace)
    {
        worktree = br.to_string();
    }

    AgentLoc {
        key: LocKey {
            host_id,
            workspace,
            worktree,
        },
        host_label,
        host_glyph,
        derived_from,
    }
}

fn format_relative_loc_title(loc: &AgentLoc, parent_loc: Option<&LocKey>) -> String {
    let mut segs: Vec<String> = Vec::new();
    let host_changed = parent_loc.is_none_or(|p| p.host_id != loc.key.host_id);
    let ws_changed = host_changed || parent_loc.is_none_or(|p| p.workspace != loc.key.workspace);

    if host_changed {
        segs.push(format!("{} {}", loc.host_glyph, loc.host_label));
    }
    if ws_changed && !loc.key.workspace.is_empty() {
        segs.push(format!("▪ {}", loc.key.workspace));
    }
    if !loc.key.worktree.is_empty() {
        segs.push(loc.key.worktree.clone());
    }
    if segs.is_empty() {
        format!("{} {}", loc.host_glyph, loc.host_label)
    } else {
        segs.join(" › ")
    }
}

struct RelTreeData<'a> {
    by_uri: HashMap<&'a str, &'a RuntimeAgent>,
    locs: HashMap<&'a str, AgentLoc>,
    states: HashMap<&'a str, AgentState>,
    parent_of: HashMap<&'a str, Option<&'a str>>,
    children_of: HashMap<&'a str, Vec<&'a str>>,
    issues_of: HashMap<&'a str, Vec<i64>>,
    matched: HashSet<&'a str>,
}

fn format_program_name(raw: &str) -> String {
    let t = raw.trim();
    match t.to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "grok" | "grok-build" => "Grok".to_string(),
        "gemini" => "Gemini".to_string(),
        _ => {
            let mut chars = t.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

impl<'a> RelTreeData<'a> {
    fn count_subtree_states(&self, uris: &[&'a str]) -> [usize; 4] {
        // Order: [blocked, done, working, idle]
        let mut counts = [0usize; 4];
        let mut stack: Vec<&'a str> = uris.to_vec();
        let mut seen: HashSet<&'a str> = HashSet::new();
        while let Some(u) = stack.pop() {
            if !seen.insert(u) {
                continue;
            }
            if let Some(&st) = self.states.get(u) {
                match st {
                    AgentState::Blocked => counts[0] += 1,
                    AgentState::Done => counts[1] += 1,
                    AgentState::Working => counts[2] += 1,
                    AgentState::Idle => counts[3] += 1,
                }
            }
            if let Some(kids) = self.children_of.get(u) {
                stack.extend(kids.iter().copied());
            }
        }
        counts
    }

    fn render_agent_row(
        &self,
        uri: &'a str,
        box_loc: &LocKey,
        multi_rt: bool,
    ) -> UiNode {
        let a = self.by_uri[uri];
        let st = self.states[uri];
        let is_ancestor_only = !self.matched.contains(uri);
        let addr = short_agent(Some(&a.uri));

        // Line 1: Program · Model · Effort (MOCK-002 v7)
        let mut title_parts: Vec<String> = Vec::new();
        if let Some(prog) = a.program.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            title_parts.push(format_program_name(prog));
        }
        if let Some(model) = a.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            title_parts.push(model.to_string());
        }
        if let Some(effort) = a.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            title_parts.push(effort.to_string());
        }
        let line1 = if title_parts.is_empty() {
            addr.clone()
        } else {
            title_parts.join(" · ")
        };

        // Line 2: addr · role · state · #issues · cross-box parent · runtime
        let mut meta_parts: Vec<String> = Vec::new();
        if !addr.is_empty() && addr != line1 {
            meta_parts.push(addr);
        }
        if let Some(role) = a.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            meta_parts.push(role.to_string());
        }
        meta_parts.push(st.label().to_string());
        if let Some(iss_list) = self.issues_of.get(uri) {
            for iss_id in iss_list.iter().take(2) {
                meta_parts.push(format!("#{iss_id}"));
            }
        }
        if let Some(Some(p_uri)) = self.parent_of.get(uri)
            && let Some(p_loc) = self.locs.get(p_uri)
            && p_loc.key != *box_loc
        {
            meta_parts.push(format!("↑ {}", short_agent(Some(p_uri))));
        }
        if multi_rt && !a.runtime.is_empty() {
            meta_parts.push(a.runtime.clone());
        }

        UiNode::Button {
            key: Some(format!("agrow:{uri}")),
            label: line1,
            variant: Some("agent_row".to_string()),
            size: Some(if is_ancestor_only { "muted" } else { "md" }.to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: Some(meta_parts.join(" · ")),
            tone: Some(if is_ancestor_only { Tone::Muted } else { st.tone() }),
            action: act_client("focus_agent", json!({ "uri": a.uri })),
        }
    }

    fn render_node_with_children(
        &self,
        ctx: &UiContext,
        uri: &'a str,
        current_loc: &LocKey,
        depth: u8,
        multi_rt: bool,
    ) -> UiNode {
        let mut items = vec![self.render_agent_row(uri, current_loc, multi_rt)];
        if let Some(kids) = self.children_of.get(uri)
            && !kids.is_empty()
        {
            let kid_nodes =
                self.render_siblings(ctx, kids, Some(uri), Some(current_loc), depth + 1, multi_rt);
            items.push(UiNode::Stack {
                key: None,
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: Some(1),
                children: kid_nodes,
            });
        }
        vstack("xs", items)
    }

    fn render_siblings(
        &self,
        ctx: &UiContext,
        siblings: &[&'a str],
        parent_uri: Option<&'a str>,
        parent_loc: Option<&LocKey>,
        depth: u8,
        multi_rt: bool,
    ) -> Vec<UiNode> {
        let mut out: Vec<UiNode> = Vec::new();
        let mut same_loc_uris: Vec<&'a str> = Vec::new();
        let mut box_order: Vec<LocKey> = Vec::new();
        let mut box_groups: HashMap<LocKey, Vec<&'a str>> = HashMap::new();

        for &u in siblings {
            let loc = &self.locs[u];
            if parent_loc.is_some_and(|p| *p == loc.key) {
                same_loc_uris.push(u);
            } else {
                if !box_groups.contains_key(&loc.key) {
                    box_order.push(loc.key.clone());
                }
                box_groups.entry(loc.key.clone()).or_default().push(u);
            }
        }

        // Render siblings sharing parent's location directly (no redundant box)
        for u in same_loc_uris {
            let loc_key = &self.locs[u].key;
            out.push(self.render_node_with_children(ctx, u, loc_key, depth, multi_rt));
        }

        // Render each distinct child/root location group as a collapsible location box
        let parent_key = parent_uri.unwrap_or("root");
        for loc_key in box_order {
            let group_uris = &box_groups[&loc_key];
            let sample_loc = &self.locs[group_uris[0]];
            let title = format_relative_loc_title(sample_loc, parent_loc);

            let counts = self.count_subtree_states(group_uris);
            let mut hextra: Vec<UiNode> = Vec::new();
            if let Some(ref base) = sample_loc.derived_from {
                hextra.push(badge_node("워크트리", Some(Tone::Warn), false));
                hextra.push(text_node(
                    format!("{base} 에서 파생"),
                    Some("muted"),
                    Some(Tone::Muted),
                ));
            }
            // Compact state dot counters (priority: blocked > working > done > idle)
            if counts[0] > 0 {
                hextra.push(badge_node(format!("! {}", counts[0]), Some(Tone::Bad), true));
            }
            if counts[2] > 0 {
                hextra.push(badge_node(format!("● {}", counts[2]), Some(Tone::Warn), true));
            }
            if counts[1] > 0 {
                hextra.push(badge_node(format!("✓ {}", counts[1]), Some(Tone::Ok), true));
            }
            if counts[3] > 0 {
                hextra.push(badge_node(format!("○ {}", counts[3]), Some(Tone::Muted), true));
            }

            let box_prefix = if sample_loc.derived_from.is_some() {
                "locbox_wt"
            } else {
                "locbox"
            };
            let box_state_key = format!(
                "{box_prefix}:{parent_key}:{depth}:{}:{}:{}",
                loc_key.host_id, loc_key.workspace, loc_key.worktree
            );
            let is_open = ctx.bool_val(&box_state_key, true);
            let children = if is_open {
                group_uris
                    .iter()
                    .map(|&u| self.render_node_with_children(ctx, u, &loc_key, depth, multi_rt))
                    .collect()
            } else {
                vec![]
            };

            let box_tone = if counts[0] > 0 {
                Some(Tone::Bad)
            } else if sample_loc.derived_from.is_some() {
                Some(Tone::Warn)
            } else {
                None
            };

            out.push(UiNode::Collapsible {
                key: Some(box_state_key.clone()),
                title,
                subtitle: None,
                open: is_open,
                tone: box_tone,
                badge: None,
                badge_tone: None,
                color: None,
                header_extra: hextra,
                summary: vec![],
                on_toggle: act_set(&box_state_key, json!(!is_open)),
                children,
            });
        }

        out
    }
}

pub(crate) fn build_agents_tab(ctx: &UiContext, cross: &CrossViewResponse) -> UiNode {
    let agent_rt = ctx.str_val("agent_rt", "");
    let agent_state = ctx.str_val("agent_state", "all");
    let agent_host = ctx.str_val("agent_host", "");
    let agent_sort = ctx.str_val("agent_sort", "tree");
    let agent_q = ctx.str_val("agent_q", "");
    let q_low = agent_q.trim().to_ascii_lowercase();

    let all_agents: Vec<&RuntimeAgent> = cross
        .agents_by_runtime
        .values()
        .flatten()
        .collect();

    let active_runtimes: Vec<String> = cross
        .agents_by_runtime
        .iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(rt, _)| rt.clone())
        .collect();
    let multi_rt = active_runtimes.len() > 1;

    let mut by_uri: HashMap<&str, &RuntimeAgent> = HashMap::new();
    let mut addr_to_uri: HashMap<String, &str> = HashMap::new();
    let mut locs: HashMap<&str, AgentLoc> = HashMap::new();
    let mut states: HashMap<&str, AgentState> = HashMap::new();
    let mut distinct_hosts: BTreeMap<String, (String, &'static str, usize)> = BTreeMap::new();

    for &a in &all_agents {
        by_uri.insert(a.uri.as_str(), a);
        addr_to_uri.insert(short_agent(Some(&a.uri)), a.uri.as_str());
        if let Some(ref addr) = a.address
            && !addr.is_empty()
        {
            addr_to_uri.insert(addr.clone(), a.uri.as_str());
        }
        let loc = extract_agent_loc(a);
        let entry = distinct_hosts
            .entry(loc.key.host_id.clone())
            .or_insert_with(|| (loc.host_label.clone(), loc.host_glyph, 0));
        entry.2 += 1;
        locs.insert(a.uri.as_str(), loc);
        states.insert(a.uri.as_str(), AgentState::from_agent(a));
    }

    // Map open issues per agent
    let mut issues_of: HashMap<&str, Vec<i64>> = HashMap::new();
    for ci in &cross.open_issues {
        let mut touched: HashSet<&str> = HashSet::new();
        for u in &ci.agent_uris {
            if let Some(canon) = by_uri
                .get(u.as_str())
                .map(|a| a.uri.as_str())
                .or_else(|| addr_to_uri.get(&short_agent(Some(u))).copied())
            {
                touched.insert(canon);
            }
        }
        for t in &ci.issue.todos {
            if t.state != "done"
                && let Some(ref ag) = t.agent
                && let Some(canon) = by_uri
                    .get(ag.as_str())
                    .map(|a| a.uri.as_str())
                    .or_else(|| addr_to_uri.get(&short_agent(Some(ag))).copied())
            {
                touched.insert(canon);
            }
        }
        for canon in touched {
            let list = issues_of.entry(canon).or_default();
            if !list.contains(&ci.issue.id) {
                list.push(ci.issue.id);
            }
        }
    }

    // Resolve parent_uri within all_agents
    let mut parent_of: HashMap<&str, Option<&str>> = HashMap::new();
    for &a in &all_agents {
        let resolved = a.parent_uri.as_deref().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == a.uri {
                return None;
            }
            if by_uri.contains_key(trimmed) {
                Some(by_uri[trimmed].uri.as_str())
            } else {
                addr_to_uri
                    .get(&short_agent(Some(trimmed)))
                    .copied()
                    .filter(|&u| u != a.uri.as_str())
            }
        });
        parent_of.insert(a.uri.as_str(), resolved);
    }

    // Compute state counts across runtime+host+search filtered pool (for state chip counts)
    let base_pool: Vec<&RuntimeAgent> = all_agents
        .iter()
        .copied()
        .filter(|a| {
            if !agent_rt.is_empty() && a.runtime != agent_rt {
                return false;
            }
            if !agent_host.is_empty() && locs[a.uri.as_str()].key.host_id != agent_host {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let loc = &locs[a.uri.as_str()];
            let iss_str = issues_of
                .get(a.uri.as_str())
                .map(|v| v.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let hay = format!(
                "{} {} {} {} {} {} {} {} {} {}",
                a.uri,
                a.role.as_deref().unwrap_or(""),
                a.program.as_deref().unwrap_or(""),
                a.model.as_deref().unwrap_or(""),
                a.project.as_deref().unwrap_or(""),
                loc.host_label,
                loc.key.workspace,
                loc.key.worktree,
                iss_str,
                a.meta
                    .as_ref()
                    .and_then(|m| m.get("job").or_else(|| m.get("tabName")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    let cnt_blocked = base_pool
        .iter()
        .filter(|a| states[a.uri.as_str()] == AgentState::Blocked)
        .count();
    let cnt_working = base_pool
        .iter()
        .filter(|a| states[a.uri.as_str()] == AgentState::Working)
        .count();
    let cnt_idle = base_pool
        .iter()
        .filter(|a| states[a.uri.as_str()] == AgentState::Idle)
        .count();
    let cnt_done = base_pool
        .iter()
        .filter(|a| states[a.uri.as_str()] == AgentState::Done)
        .count();

    let matched: HashSet<&str> = base_pool
        .iter()
        .filter(|a| {
            agent_state == "all" || states[a.uri.as_str()].key() == agent_state.as_str()
        })
        .map(|a| a.uri.as_str())
        .collect();

    // Preserve ancestors of matched nodes so hierarchy never breaks
    let mut visible: HashSet<&str> = matched.clone();
    for &u in &matched {
        let mut cur = parent_of.get(u).copied().flatten();
        let mut hops = 0u8;
        while let Some(p) = cur {
            if hops >= 12 || !visible.insert(p) {
                break;
            }
            cur = parent_of.get(p).copied().flatten();
            hops += 1;
        }
    }

    // Build visible children & roots
    let mut children_of: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut roots: Vec<&str> = Vec::new();
    for &u in &visible {
        match parent_of.get(u).copied().flatten() {
            Some(p) if visible.contains(p) => {
                children_of.entry(p).or_default().push(u);
            }
            _ => roots.push(u),
        }
    }
    let sort_uris = |list: &mut Vec<&str>| {
        if agent_sort == "state" {
            list.sort_by(|&a, &b| {
                states[a]
                    .sort_rank()
                    .cmp(&states[b].sort_rank())
                    .then_with(|| a.cmp(b))
            });
        } else {
            list.sort();
        }
    };
    sort_uris(&mut roots);
    for list in children_of.values_mut() {
        sort_uris(list);
    }

    // Toolbar (MOCK-002 v7): Row 1 search + sort toggle, Row 2 state pills, Row 3 host/runtime pills
    let search_row = UiNode::Stack {
        key: Some("agents_search_row".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![
            UiNode::Input {
                key: "agent_q".to_string(),
                label: None,
                value: agent_q,
                placeholder: Some("모델 · 주소 · 이슈 · 폴더 검색".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("agent_q", json!("$value"))),
                on_submit: None,
            },
            UiNode::Button {
                key: Some("btn_agent_sort".to_string()),
                label: if agent_sort == "state" {
                    "⇕ 상태 순".to_string()
                } else {
                    "⇕ 위계 순".to_string()
                },
                variant: Some("default".to_string()),
                size: Some("sm".to_string()),
                pressed: agent_sort == "state",
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set(
                    "agent_sort",
                    json!(if agent_sort == "state" { "tree" } else { "state" }),
                ),
            },
        ],
    };

    let mut state_row: Vec<UiNode> = vec![filter_chip_badged(
        "전체",
        Some(base_pool.len().to_string()),
        None,
        agent_state == "all",
        act_set("agent_state", json!("all")),
    )];
    for (st, cnt) in [
        (AgentState::Working, cnt_working),
        (AgentState::Blocked, cnt_blocked),
        (AgentState::Idle, cnt_idle),
        (AgentState::Done, cnt_done),
    ] {
        if cnt > 0 || agent_state == st.key() {
            let next = if agent_state == st.key() { "all" } else { st.key() };
            state_row.push(filter_chip_badged(
                st.label(),
                Some(cnt.to_string()),
                Some(st.tone()),
                agent_state == st.key(),
                act_set("agent_state", json!(next)),
            ));
        }
    }

    let mut toolbar_rows = vec![
        search_row,
        UiNode::Stack {
            key: Some("agents_state_row".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: state_row,
        },
    ];

    if distinct_hosts.len() > 1 || multi_rt {
        let mut host_row: Vec<UiNode> = Vec::new();
        if distinct_hosts.len() > 1 {
            for (hid, (hlbl, glyph, cnt)) in &distinct_hosts {
                let active = agent_host == *hid;
                host_row.push(filter_chip_badged(
                    &format!("{glyph} {hlbl}"),
                    Some(cnt.to_string()),
                    None,
                    active,
                    act_set("agent_host", json!(if active { "" } else { hid.as_str() })),
                ));
            }
            host_row.push(text_node(
                "호스트를 누르면 그 호스트만",
                Some("muted"),
                Some(Tone::Muted),
            ));
        }
        if multi_rt {
            for rt in &active_runtimes {
                let mut chars = rt.chars();
                let label = match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => continue,
                };
                let active = agent_rt == *rt;
                host_row.push(filter_chip(
                    &label,
                    active,
                    act_set("agent_rt", json!(if active { "" } else { rt.as_str() })),
                ));
            }
        }
        toolbar_rows.push(UiNode::Stack {
            key: Some("agents_host_row".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: host_row,
        });
    }

    let toolbar = vstack("xs", toolbar_rows);

    let tree_nodes = if roots.is_empty() {
        vec![empty_card("표시할 에이전트가 없습니다.", None, None)]
    } else {
        let data = RelTreeData {
            by_uri,
            locs,
            states,
            parent_of,
            children_of,
            issues_of,
            matched,
        };
        data.render_siblings(ctx, &roots, None, None, 0, multi_rt)
    };

    UiNode::Stack {
        key: Some("panel_agents".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![toolbar, vstack("sm", tree_nodes)],
    }
}

// =========================================================================
// 문서 tab — MOCK-001 v2
// =========================================================================

fn doc_open_count(d: &Doc) -> usize {
    match d.open.as_ref() {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as usize,
        Some(Value::Array(arr)) => arr.len(),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

fn doc_kind_label(raw: Option<&str>) -> (&'static str, Tone) {
    match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "mockup" | "mock" => ("목업", Tone::Accent),
        "decision" | "dec" => ("결정", Tone::Info),
        "progress" | "report" | "rpt" => ("보고", Tone::Ok),
        _ => ("문서", Tone::Muted),
    }
}

fn doc_state_label(d: &Doc) -> (String, Tone) {
    let open_n = doc_open_count(d);
    if open_n > 0 {
        return (format!("결정 {open_n} 열림"), Tone::Warn);
    }
    let st = d.state.as_deref().unwrap_or("").trim();
    let low = st.to_ascii_lowercase();
    if low.contains("final") || low.contains("approved") || low.contains("confirm") || st.contains("확정") || st.contains("승인") {
        ("확정".to_string(), Tone::Ok)
    } else if low.contains("review") || low.contains("pending") || st.contains("검토") {
        ("검토 요청".to_string(), Tone::Warn)
    } else if low.contains("superseded") || low.contains("replaced") || st.contains("대체") {
        ("대체됨".to_string(), Tone::Muted)
    } else if low.is_empty() || low == "draft" || st == "초안" {
        ("초안".to_string(), Tone::Default)
    } else {
        (st.to_string(), Tone::Default)
    }
}

fn doc_timestamp_str(d: &Doc) -> &str {
    if !d.updated.trim().is_empty() {
        &d.updated
    } else {
        &d.created
    }
}

fn kst_offset() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).expect("valid UTC+9 offset")
}

fn kst_date_group(iso: &str, today_kst: chrono::NaiveDate) -> String {
    let Ok(dt) = DateTime::parse_from_rfc3339(iso) else {
        return "날짜 없음".to_string();
    };
    let d = dt.with_timezone(&kst_offset()).date_naive();
    let delta = (today_kst - d).num_days();
    if delta == 0 {
        "오늘".to_string()
    } else if delta == 1 {
        "어제".to_string()
    } else {
        format!("{}월 {}일", d.month(), d.day())
    }
}

fn kst_mm_dd(iso: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(iso).ok()?;
    let k = dt.with_timezone(&kst_offset());
    Some(format!("{:02}-{:02}", k.month(), k.day()))
}

fn render_doc_card(d: &Doc) -> UiNode {
    let (kind_lbl, kind_tone) = doc_kind_label(d.kind.as_deref());
    let (st_lbl, st_tone) = doc_state_label(d);
    let doc_ref = if !d.path.trim().is_empty() {
        d.path.clone()
    } else {
        d.id.clone().unwrap_or_default()
    };
    let title = d.title.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&d.path);
    let url = format!("/doc?p={}", pct_encode_query(&doc_ref));

    let mut top_left = vec![badge_node(kind_lbl, Some(kind_tone), false)];
    if let Some(ref id) = d.id
        && !id.trim().is_empty()
    {
        top_left.push(badge_node(id.clone(), Some(Tone::Muted), true));
    }
    top_left.push(UiNode::Text {
        key: None,
        text: title.to_string(),
        variant: Some("body".to_string()),
        tone: None,
        bold: true,
        clamp: None,
        pre: false,
    });

    let top_right = vec![
        badge_node(st_lbl, Some(st_tone), false),
        UiNode::Button {
            key: None,
            label: "열기 ↗".to_string(),
            variant: Some("ghost".to_string()),
            size: Some("sm".to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: Some(Tone::Info),
            action: act_client(
                "open_url",
                json!({
                    "url": url,
                    "path": doc_ref,
                    "doc_id": d.id.clone().unwrap_or_default()
                }),
            ),
        },
    ];

    let top_line = UiNode::Stack {
        key: None,
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: true,
        align: Some("center".to_string()),
        justify: Some("between".to_string()),
        pad: None,
        tone: None,
        indent: None,
        children: vec![hstack("xs", true, top_left), hstack("xs", false, top_right)],
    };

    let mut meta_bits: Vec<String> = Vec::new();
    if let Some(ref proj) = d.project
        && !proj.trim().is_empty()
    {
        let (clean_p, _) = clean_path_tail(proj.trim());
        if !clean_p.is_empty() {
            meta_bits.push(clean_p);
        }
    }
    if let Some(v) = d.version
        && v > 0
    {
        meta_bits.push(format!("v{v}"));
    }
    if let Some(mmdd) = kst_mm_dd(doc_timestamp_str(d)) {
        meta_bits.push(mmdd);
    }
    if let Some(author) = d
        .author
        .as_deref()
        .or(d.owner.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_bits.push(short_agent(Some(author)));
    }

    let mut children = vec![top_line];
    if !meta_bits.is_empty() {
        children.push(text_node(
            meta_bits.join(" · "),
            Some("muted"),
            Some(Tone::Muted),
        ));
    }

    UiNode::Card {
        key: Some(format!("doc:{}", doc_ref)),
        title: None,
        subtitle: None,
        badge: None,
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children,
    }
}

pub(crate) async fn build_docs_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let doc_filter = ctx.str_val("doc_filter", "");
    let doc_sort = ctx.str_val("doc_sort", "recent");
    let doc_search = ctx.str_val("doc_search", "");
    let q_low = doc_search.trim().to_ascii_lowercase();

    let all = state.db.list_docs().await?.items;
    let open_dec_cnt = all.iter().filter(|d| doc_open_count(d) > 0).count();

    let mut filtered: Vec<Doc> = all
        .into_iter()
        .filter(|d| {
            if doc_filter == "open" {
                if doc_open_count(d) == 0 {
                    return false;
                }
            } else if !doc_filter.is_empty()
                && d.kind.as_deref().unwrap_or("").to_ascii_lowercase() != doc_filter
            {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {} {}",
                d.id.as_deref().unwrap_or(""),
                d.title.as_deref().unwrap_or(""),
                d.project.as_deref().unwrap_or(""),
                d.author.as_deref().unwrap_or(""),
                d.path
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    if doc_sort == "id" {
        filtered.sort_by(|a, b| {
            a.id.as_deref()
                .unwrap_or(&a.path)
                .cmp(b.id.as_deref().unwrap_or(&b.path))
        });
    } else {
        filtered.sort_by(|a, b| {
            let ta = DateTime::parse_from_rfc3339(doc_timestamp_str(a))
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0);
            let tb = DateTime::parse_from_rfc3339(doc_timestamp_str(b))
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0);
            tb.cmp(&ta).then_with(|| a.path.cmp(&b.path))
        });
    }

    let mut chips = vec![filter_chip(
        "전체",
        doc_filter.is_empty(),
        act_set("doc_filter", json!("")),
    )];
    if open_dec_cnt > 0 || doc_filter == "open" {
        chips.push(filter_chip_badged(
            "열린 결정",
            Some(open_dec_cnt.to_string()),
            Some(Tone::Warn),
            doc_filter == "open",
            act_set("doc_filter", json!("open")),
        ));
    }
    chips.push(filter_chip(
        "목업",
        doc_filter == "mockup",
        act_set("doc_filter", json!("mockup")),
    ));
    chips.push(filter_chip(
        "결정",
        doc_filter == "decision",
        act_set("doc_filter", json!("decision")),
    ));
    chips.push(filter_chip(
        "보고",
        doc_filter == "progress",
        act_set("doc_filter", json!("progress")),
    ));

    let toolbar = vstack(
        "xs",
        vec![
            hstack(
                "xs",
                true,
                vec![
                    UiNode::Input {
                        key: "doc_search".to_string(),
                        label: None,
                        value: doc_search,
                        placeholder: Some("문서 ID · 제목 · 프로젝트 찾기".to_string()),
                        input_type: Some("search".to_string()),
                        mono: false,
                        disabled: false,
                        on_change: Some(act_set("doc_search", json!("$value"))),
                        on_submit: None,
                    },
                    UiNode::Select {
                        key: "doc_sort".to_string(),
                        label: None,
                        value: doc_sort.clone(),
                        options: vec![
                            SelectOption {
                                value: "recent".to_string(),
                                label: "최근 수정".to_string(),
                            },
                            SelectOption {
                                value: "id".to_string(),
                                label: "ID순".to_string(),
                            },
                        ],
                        disabled: false,
                        on_change: Some(act_set("doc_sort", json!("$value"))),
                    },
                ],
            ),
            hstack("xs", true, chips),
        ],
    );

    let list_node = if filtered.is_empty() {
        empty_card("표시할 문서가 없습니다.", None, None)
    } else if doc_sort == "recent" {
        let today_kst = Utc::now().with_timezone(&kst_offset()).date_naive();
        let mut sections: Vec<UiNode> = Vec::new();
        let mut cur_group: Option<String> = None;
        let mut cur_cards: Vec<UiNode> = Vec::new();

        let flush = |sections: &mut Vec<UiNode>, grp: Option<String>, cards: &mut Vec<UiNode>| {
            if let Some(g) = grp
                && !cards.is_empty()
            {
                let mut block = vec![UiNode::Text {
                    key: None,
                    text: g,
                    variant: Some("muted".to_string()),
                    tone: Some(Tone::Muted),
                    bold: true,
                    clamp: None,
                    pre: false,
                }];
                block.append(cards);
                sections.push(vstack("xs", block));
            }
        };

        for d in &filtered {
            let grp = kst_date_group(doc_timestamp_str(d), today_kst);
            if cur_group.as_deref() != Some(grp.as_str()) {
                flush(&mut sections, cur_group.take(), &mut cur_cards);
                cur_group = Some(grp);
            }
            cur_cards.push(render_doc_card(d));
        }
        flush(&mut sections, cur_group, &mut cur_cards);
        vstack("md", sections)
    } else {
        vstack("xs", filtered.iter().map(render_doc_card).collect())
    };

    Ok(UiNode::Stack {
        key: Some("panel_docs".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![toolbar, list_node],
    })
}

pub(crate) async fn build_events_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let ev_filter = ctx.str_val("ev_filter", "");
    let ev_search = ctx.str_val("ev_search", "");
    let ev_live = ctx.bool_val("ev_live", true);
    let q_low = ev_search.trim().to_ascii_lowercase();

    let all = state.db.list_events(80, None).await?;
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|ev| {
            let k = ev.kind.to_ascii_lowercase();
            if !ev_filter.is_empty() {
                if ev_filter == "policy" {
                    if !(k.starts_with("policy")
                        || k.starts_with("sync")
                        || k.starts_with("check_public")
                        || k.starts_with("local_config"))
                    {
                        return false;
                    }
                } else if !k.starts_with(&ev_filter) {
                    return false;
                }
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {}",
                ev.kind,
                ev.entity_type.as_deref().unwrap_or(""),
                ev.entity_id.as_deref().unwrap_or(""),
                ev.actor.as_deref().unwrap_or(""),
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    let count = filtered.len();
    let toolbar = vstack(
        "xs",
        vec![
            UiNode::Input {
                key: "ev_search".to_string(),
                label: None,
                value: ev_search,
                placeholder: Some("종류 · 대상 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("ev_search", json!("$value"))),
                on_submit: None,
            },
            hstack(
                "xs",
                true,
                vec![
                    filter_chip("전체", ev_filter.is_empty(), act_set("ev_filter", json!(""))),
                    filter_chip("에이전트", ev_filter == "agent", act_set("ev_filter", json!("agent"))),
                    filter_chip("TODO", ev_filter == "todo", act_set("ev_filter", json!("todo"))),
                    filter_chip("훅", ev_filter == "hook", act_set("ev_filter", json!("hook"))),
                    filter_chip("질문", ev_filter == "question", act_set("ev_filter", json!("question"))),
                    filter_chip("정책 · 동기화", ev_filter == "policy", act_set("ev_filter", json!("policy"))),
                ],
            ),
        ],
    );

    let rows: Vec<UiNode> = if filtered.is_empty() {
        vec![empty_card("기록이 없습니다.", None, None)]
    } else {
        filtered
            .into_iter()
            .take(60)
            .map(|ev| {
                let target = [
                    ev.entity_type.as_deref(),
                    ev.entity_id.as_deref(),
                    ev.actor.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                hstack(
                    "sm",
                    true,
                    vec![
                        text_node(hms_time(&ev.created_at), Some("mono"), Some(Tone::Muted)),
                        badge_node(ev.kind, None, true),
                        text_node(
                            if target.is_empty() { "-".to_string() } else { target },
                            Some("muted"),
                            Some(Tone::Muted),
                        ),
                    ],
                )
            })
            .collect()
    };

    Ok(UiNode::Card {
        key: Some("panel_events".to_string()),
        title: Some("실시간 감사 기록".to_string()),
        subtitle: Some("SSE /api/v1/events/stream".to_string()),
        badge: Some(format!("{count}건")),
        badge_tone: None,
        tone: None,
        header_extra: vec![UiNode::Toggle {
            key: "ev_live".to_string(),
            label: "실시간".to_string(),
            checked: ev_live,
            disabled: false,
            write_gated: false,
            on_change: act_set("ev_live", json!(!ev_live)),
        }],
        children: vec![toolbar, vstack("xs", rows)],
    })
}
