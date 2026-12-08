mod actions;
mod core_tabs;
mod issues_tab;
mod settings_tabs;

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use omode_common::{RolesDoc, RuntimeAgent, now_iso};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db::HubError;
use crate::server::{
    AppError, AppState, get_sync_status_value, is_authorized, read_policy_json,
};

pub use actions::post_ui_action;

pub const SDUI_VERSION: u32 = 1;

pub const CORE_TABS: &[(&str, &str)] = &[
    ("issues", "이슈"),
    ("questions", "질문"),
    ("agents", "관계"),
    ("docs", "문서"),
];

pub const SETTINGS_TABS: &[(&str, &str)] = &[
    ("events", "감사 기록"),
    ("roles", "역할 · 모델"),
    ("baton", "바통 전환 규칙"),
    ("programs", "프로그램 실행"),
    ("sync", "4도구 동기화"),
    ("security", "내장 지침 · 보안"),
];

#[derive(Debug, Default)]
pub struct UiRuntimeCache {
    pub last_sync_report: Option<Value>,
    pub last_check_public: Option<Value>,
    pub last_saved_banner: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Default,
    Muted,
    Accent,
    Info,
    Ok,
    Warn,
    Bad,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiAction {
    ViewState {
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        set: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        toggle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clear_prefix: Option<String>,
    },
    Server {
        name: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        payload: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        collect_keys: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirm: Option<String>,
    },
    Client {
        name: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        payload: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableColumn {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mono: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableRow {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_click: Option<UiAction>,
    pub cells: Vec<UiNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvItem {
    pub label: String,
    pub value: UiNode,
}

/// 13 SDUI primitive nodes shared by Web DOM, Paseo embed, and Herdr GPUI renderers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiNode {
    Stack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        dir: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        wrap: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        justify: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pad: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        indent: Option<u8>,
        children: Vec<UiNode>,
    },
    Grid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        columns: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_col_px: Option<u16>,
        children: Vec<UiNode>,
    },
    Card {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge_tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        header_extra: Vec<UiNode>,
        children: Vec<UiNode>,
    },
    Collapsible {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        open: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge_tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        header_extra: Vec<UiNode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        summary: Vec<UiNode>,
        on_toggle: UiAction,
        children: Vec<UiNode>,
    },
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "is_false")]
        bold: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clamp: Option<u8>,
        #[serde(default, skip_serializing_if = "is_false")]
        pre: bool,
    },
    Badge {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        #[serde(default, skip_serializing_if = "is_false")]
        dot: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        mono: bool,
    },
    Button {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        pressed: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        write_gated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<Tone>,
        action: UiAction,
    },
    Input {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_type: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        mono: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<UiAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_submit: Option<UiAction>,
    },
    Textarea {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        #[serde(default, skip_serializing_if = "is_false")]
        mono: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
    },
    Select {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        value: String,
        options: Vec<SelectOption>,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<UiAction>,
    },
    Toggle {
        key: String,
        label: String,
        checked: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        write_gated: bool,
        on_change: UiAction,
    },
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        columns: Vec<TableColumn>,
        rows: Vec<TableRow>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty_text: Option<String>,
    },
    Kv {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        items: Vec<KvItem>,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiTabItem {
    pub id: String,
    pub label: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge_tone: Option<Tone>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dot_tone: Option<Tone>,
    pub active: bool,
    pub action: UiAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiAuthMeta {
    pub write_auth_required: bool,
    pub read_auth_required: bool,
    pub authenticated: bool,
    pub can_write: bool,
    pub auth_mode: String,
    pub policy_storage: String,
    pub sync_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiTreeMeta {
    pub auth: UiAuthMeta,
    pub sse_url: String,
    pub last_event_id: i64,
    pub time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiTreeResponse {
    pub version: u32,
    pub tab: String,
    pub viewport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub tabs: Vec<UiTabItem>,
    pub header: UiNode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub banners: Vec<UiNode>,
    pub body: UiNode,
    pub meta: UiTreeMeta,
}

#[derive(Debug, Deserialize)]
pub struct UiTreeQuery {
    pub tab: Option<String>,
    pub viewport: Option<String>,
    pub runtime: Option<String>,
    pub state: Option<String>,
}

pub(crate) struct UiContext {
    pub tab: String,
    pub viewport: String,
    pub runtime: Option<String>,
    pub ui_state: Map<String, Value>,
    pub can_write: bool,
    pub auth: UiAuthMeta,
}

impl UiContext {
    pub fn is_wide(&self) -> bool {
        self.viewport != "compact"
    }

    pub fn str_val(&self, key: &str, default: &str) -> String {
        self.ui_state
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| default.to_string())
    }

    pub fn opt_bool(&self, key: &str) -> Option<bool> {
        self.ui_state.get(key).and_then(Value::as_bool)
    }

    pub fn bool_val(&self, key: &str, default: bool) -> bool {
        self.opt_bool(key).unwrap_or(default)
    }
}

pub(crate) fn normalize_tab(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("issues").to_ascii_lowercase().as_str() {
        "" | "dash" | "overview" | "issues" => "issues".to_string(),
        "questions" | "qs" => "questions".to_string(),
        "agents" | "rel" | "relations" => "agents".to_string(),
        "docs" => "docs".to_string(),
        "events" => "events".to_string(),
        "roles" => "roles".to_string(),
        "baton" => "baton".to_string(),
        "programs" => "programs".to_string(),
        "sync" => "sync".to_string(),
        "security" | "sec" => "security".to_string(),
        _ => "issues".to_string(),
    }
}

pub(crate) fn normalize_viewport(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("wide").to_ascii_lowercase().as_str() {
        "compact" | "narrow" | "embed" | "sidebar" => "compact".to_string(),
        _ => "wide".to_string(),
    }
}

pub(crate) fn normalize_runtime_opt(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim().to_ascii_lowercase();
    if matches!(s.as_str(), "herdr" | "paseo" | "loom" | "orca") {
        Some(s)
    } else {
        None
    }
}

pub(crate) fn parse_state_param(raw: Option<&str>) -> Map<String, Value> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Map::new();
    };
    serde_json::from_str::<Value>(s)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub(crate) fn act_set(k: &str, v: Value) -> UiAction {
    let mut set = Map::new();
    set.insert(k.to_string(), v);
    UiAction::ViewState {
        set,
        toggle: None,
        clear_prefix: None,
    }
}

pub(crate) fn act_set_many(pairs: &[(&str, Value)], clear_prefix: Option<&str>) -> UiAction {
    let mut set = Map::new();
    for (k, v) in pairs {
        set.insert((*k).to_string(), v.clone());
    }
    UiAction::ViewState {
        set,
        toggle: None,
        clear_prefix: clear_prefix.map(str::to_string),
    }
}

pub(crate) fn act_server(
    name: &str,
    payload: Value,
    collect_keys: Vec<String>,
    confirm: Option<&str>,
) -> UiAction {
    UiAction::Server {
        name: name.to_string(),
        payload,
        collect_keys,
        confirm: confirm.map(str::to_string),
    }
}

pub(crate) fn act_client(name: &str, payload: Value) -> UiAction {
    UiAction::Client {
        name: name.to_string(),
        payload,
    }
}

pub(crate) fn text_node(text: impl Into<String>, variant: Option<&str>, tone: Option<Tone>) -> UiNode {
    UiNode::Text {
        key: None,
        text: text.into(),
        variant: variant.map(str::to_string),
        tone,
        bold: false,
        clamp: None,
        pre: false,
    }
}

pub(crate) fn badge_node(label: impl Into<String>, tone: Option<Tone>, mono: bool) -> UiNode {
    UiNode::Badge {
        key: None,
        label: label.into(),
        tone,
        dot: false,
        color: None,
        mono,
    }
}

pub(crate) fn vstack(gap: &str, children: Vec<UiNode>) -> UiNode {
    UiNode::Stack {
        key: None,
        dir: "v".to_string(),
        gap: Some(gap.to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children,
    }
}

pub(crate) fn hstack(gap: &str, wrap: bool, children: Vec<UiNode>) -> UiNode {
    UiNode::Stack {
        key: None,
        dir: "h".to_string(),
        gap: Some(gap.to_string()),
        wrap,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children,
    }
}

pub(crate) fn empty_card(title: &str, desc: Option<&str>, action: Option<UiNode>) -> UiNode {
    let mut children = vec![UiNode::Text {
        key: None,
        text: title.to_string(),
        variant: Some("heading".to_string()),
        tone: Some(Tone::Default),
        bold: true,
        clamp: None,
        pre: false,
    }];
    if let Some(d) = desc {
        children.push(text_node(d, Some("muted"), Some(Tone::Muted)));
    }
    if let Some(a) = action {
        children.push(a);
    }
    UiNode::Card {
        key: None,
        title: None,
        subtitle: None,
        badge: None,
        badge_tone: None,
        tone: Some(Tone::Muted),
        header_extra: vec![],
        children,
    }
}

pub(crate) fn rel_time(iso: Option<&str>) -> String {
    let Some(s) = iso.filter(|v| !v.trim().is_empty()) else {
        return "-".to_string();
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(s) else {
        return "-".to_string();
    };
    let diff = (Utc::now() - dt.with_timezone(&Utc)).num_seconds().max(0);
    if diff < 45 {
        "방금".to_string()
    } else if diff < 3600 {
        format!("{}분 전", diff / 60)
    } else if diff < 86400 {
        format!("{}시간 전", diff / 3600)
    } else {
        format!("{}일 전", diff / 86400)
    }
}

pub(crate) fn hms_time(iso: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
        return dt.format("%H:%M:%S").to_string();
    }
    "--:--:--".to_string()
}

pub(crate) fn short_agent(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    for p in ["herdr://", "paseo://", "loom://", "orca://"] {
        let pb = p.as_bytes();
        if s.len() >= pb.len() && s.as_bytes()[..pb.len()].eq_ignore_ascii_case(pb) {
            return s[pb.len()..].to_string();
        }
    }
    s.to_string()
}

pub(crate) fn effective_agent_role(a: &RuntimeAgent) -> Option<&str> {
    a.meta
        .as_ref()
        .and_then(|m| m.get("job"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| a.role.as_deref().map(str::trim).filter(|s| !s.is_empty()))
}

pub(crate) fn is_agent_kept(a: &RuntimeAgent) -> bool {
    a.meta
        .as_ref()
        .and_then(|m| m.get("keep"))
        .is_some_and(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64() == Some(1),
            Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true"),
            _ => false,
        })
}

pub(crate) fn is_permanent_agent(a: &RuntimeAgent) -> bool {
    let eff = effective_agent_role(a)
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(eff.as_str(), "root" | "lead") || is_agent_kept(a)
}

pub(crate) fn agent_role_kr(role: &str) -> &str {
    match role.trim().to_ascii_lowercase().as_str() {
        "root" => "루트",
        "lead" => "총괄",
        "planner" => "플래너",
        "designer" => "디자이너",
        "reviewer" => "리뷰어",
        "inquiry-resolver" => "문의 담당",
        "worker-easy" | "worker-mid" | "worker-high" | "worker" => "워커",
        _ => role.trim(),
    }
}

pub(crate) fn question_part_id(part: &Value, idx: usize) -> String {
    ["id", "key"]
        .into_iter()
        .find_map(|field| {
            part.get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("p{}", idx + 1))
}

pub(crate) fn short_doc_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "문서".to_string();
    }
    let norm = trimmed.replace('\\', "/");
    let base = norm
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(trimmed);
    let stem = base
        .strip_suffix(".html")
        .or_else(|| base.strip_suffix(".HTML"))
        .or_else(|| base.strip_suffix(".htm"))
        .or_else(|| base.strip_suffix(".HTM"))
        .or_else(|| base.strip_suffix(".md"))
        .or_else(|| base.strip_suffix(".MD"))
        .unwrap_or(base)
        .trim();
    if stem.is_empty() {
        return "문서".to_string();
    }
    for prefix in ["MOCK-", "DEC-", "RPT-"] {
        let plen = prefix.len();
        if stem.len() > plen && stem.as_bytes()[..plen].eq_ignore_ascii_case(prefix.as_bytes()) {
            let rest = &stem[plen..];
            let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 {
                let after = &rest[digits_len..];
                if after.is_empty()
                    || after.starts_with('-')
                    || after.starts_with('_')
                    || after.starts_with('.')
                {
                    return format!("{prefix}{}", &rest[..digits_len]);
                }
            }
        }
    }
    let mut chars = stem.chars();
    let short: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

pub(crate) fn pct_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

pub(crate) fn auth_meta_for(state: &AppState, headers: &HeaderMap) -> UiAuthMeta {
    let token = state.effective_token();
    let write_auth_required = token.is_some();
    let read_auth_required = write_auth_required && state.require_read_auth;
    let authenticated = match token {
        Some(expected) => is_authorized(headers, expected),
        None => true,
    };
    let can_write = !write_auth_required || authenticated;
    let (sync_available, _, _, _) = state.sync_capability();
    let policy_storage = if state.policy_dir_writable() {
        "policy-dir"
    } else {
        "data-overlay"
    };
    UiAuthMeta {
        write_auth_required,
        read_auth_required,
        authenticated,
        can_write,
        auth_mode: state.auth_mode().to_string(),
        policy_storage: policy_storage.to_string(),
        sync_available,
    }
}

pub async fn get_ui_tree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<UiTreeQuery>,
) -> Result<Json<UiTreeResponse>, AppError> {
    let tab = normalize_tab(q.tab.as_deref());
    let viewport = normalize_viewport(q.viewport.as_deref());
    let runtime = normalize_runtime_opt(q.runtime.as_deref());
    let ui_state = parse_state_param(q.state.as_deref());
    let auth = auth_meta_for(&state, &headers);
    let tree = build_ui_tree(&state, tab, viewport, runtime, ui_state, auth).await?;
    Ok(Json(tree))
}

pub(crate) async fn build_ui_tree(
    state: &AppState,
    mut tab: String,
    viewport: String,
    runtime: Option<String>,
    ui_state: Map<String, Value>,
    auth: UiAuthMeta,
) -> Result<UiTreeResponse, HubError> {
    if viewport == "compact" && !CORE_TABS.iter().any(|&(id, _)| id == tab) {
        tab = "issues".to_string();
    }
    let ctx = UiContext {
        tab: tab.clone(),
        viewport: viewport.clone(),
        runtime: runtime.clone(),
        ui_state,
        can_write: auth.can_write,
        auth: auth.clone(),
    };

    let cross = state.db.get_cross_view(None, None, None, 30, 50).await?;
    let tracking_all = state.db.get_tracking(Some("all"), None).await?;
    let all_questions = state.db.list_questions(None).await?.items;
    let all_docs = state.db.list_docs().await?.items;
    let last_event_id = state.db.latest_event_id().await?;

    let cached_sync = state.ui_cache.read().await.last_sync_report.clone();
    let run_sync_check = ctx.tab == "sync" && cached_sync.is_none();
    let sync_status = if ctx.is_wide() || ctx.tab == "sync" {
        get_sync_status_value(state, run_sync_check).await.ok()
    } else {
        None
    };
    let drift_report = cached_sync.as_ref().or_else(|| {
        sync_status.as_ref().and_then(|s| s.get("report")).filter(|v| !v.is_null())
    });
    let drift_count = drift_report
        .and_then(|r| r.get("changedCount"))
        .and_then(Value::as_i64);
    let sync_avail = sync_status
        .as_ref()
        .and_then(|s| s.get("available"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Header: empty Stack on compact (single 1-line host bar); minimal non-empty pills on wide.
    let header = if !ctx.is_wide() {
        hstack("sm", true, vec![])
    } else {
        let mut header_pills: Vec<UiNode> = Vec::new();
        for rt in ["herdr", "paseo", "loom", "orca"] {
            let list = cross.agents_by_runtime.get(rt).map(Vec::as_slice).unwrap_or(&[]);
            if list.is_empty() {
                continue;
            }
            let active = list
                .iter()
                .filter(|a| {
                    matches!(
                        a.status.as_deref().unwrap_or("").to_ascii_lowercase().as_str(),
                        "active" | "working" | "running" | "busy"
                    )
                })
                .count();
            let label = format!("{}{}", rt[..1].to_ascii_uppercase(), &rt[1..]);
            header_pills.push(UiNode::Badge {
                key: None,
                label: format!("{label} {active}/{}", list.len()),
                tone: if active > 0 { Some(Tone::Ok) } else { None },
                dot: active > 0,
                color: None,
                mono: false,
            });
        }
        if sync_avail && let Some(n) = drift_count && n > 0 {
            header_pills.push(UiNode::Button {
                key: Some("hdr_drift".to_string()),
                label: format!("드리프트 {n}건"),
                variant: Some("pill".to_string()),
                size: Some("sm".to_string()),
                pressed: false,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: Some(Tone::Warn),
                action: act_set("tab", json!("sync")),
            });
        }
        header_pills.push(UiNode::Button {
            key: Some("hdr_refresh".to_string()),
            label: "새로고침".to_string(),
            variant: Some("pill".to_string()),
            size: Some("sm".to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: None,
            action: act_client("refresh", Value::Null),
        });
        hstack("sm", true, header_pills)
    };

    // Banners (saved notice, read-only token unlock banner)
    let mut banners = Vec::new();
    if auth.write_auth_required && !auth.authenticated && !auth.read_auth_required {
        banners.push(UiNode::Card {
            key: Some("banner_readonly".to_string()),
            title: Some("보기 전용 · 변경은 OMODE_HUB_TOKEN이 필요합니다".to_string()),
            subtitle: None,
            badge: Some("D3=2".to_string()),
            badge_tone: Some(Tone::Warn),
            tone: Some(Tone::Warn),
            header_extra: vec![],
            children: vec![hstack(
                "sm",
                true,
                vec![
                    UiNode::Input {
                        key: "hub_token".to_string(),
                        label: None,
                        value: String::new(),
                        placeholder: Some("OMODE_HUB_TOKEN 입력".to_string()),
                        input_type: Some("password".to_string()),
                        mono: true,
                        disabled: false,
                        on_change: None,
                        on_submit: Some(act_client("set_token", json!({ "input_key": "hub_token" }))),
                    },
                    UiNode::Button {
                        key: Some("btn_unlock".to_string()),
                        label: "잠금 해제".to_string(),
                        variant: Some("primary".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: false,
                        write_gated: false,
                        badge: None,
                        tone: None,
                        action: act_client("set_token", json!({ "input_key": "hub_token" })),
                    },
                ],
            )],
        });
    }
    if auth.can_write
        && let Some(msg) = state.ui_cache.read().await.last_saved_banner.clone()
    {
        banners.push(UiNode::Card {
            key: Some("banner_saved".to_string()),
            title: Some(msg),
            subtitle: None,
            badge: Some("저장됨".to_string()),
            badge_tone: Some(Tone::Ok),
            tone: Some(Tone::Ok),
            header_extra: vec![
                UiNode::Button {
                    key: Some("btn_go_sync".to_string()),
                    label: "동기화 미리보기".to_string(),
                    variant: Some("primary".to_string()),
                    size: Some("sm".to_string()),
                    pressed: false,
                    disabled: false,
                    write_gated: false,
                    badge: None,
                    tone: None,
                    action: act_set("tab", json!("sync")),
                },
                UiNode::Button {
                    key: Some("btn_dismiss_saved".to_string()),
                    label: "닫기".to_string(),
                    variant: Some("ghost".to_string()),
                    size: Some("sm".to_string()),
                    pressed: false,
                    disabled: !auth.can_write,
                    write_gated: true,
                    badge: None,
                    tone: None,
                    action: act_server("dismiss_saved", Value::Null, vec![], None),
                },
            ],
            children: vec![],
        });
    }

    // Tab badges (MOCK-006 v3): actionable counts only, omit when 0; agents has NO badge.
    let (att_issues_cnt, new_done_cnt) = issues_tab::count_issue_tab_badges(&tracking_all);
    let open_qs_cnt = all_questions.iter().filter(|q| q.status == "open").count();
    let open_docs_cnt = core_tabs::count_open_decision_docs(&all_docs);

    let mut badge_map: HashMap<&str, (String, Option<Tone>)> = HashMap::new();
    let mut dot_map: HashMap<&str, Option<Tone>> = HashMap::new();
    if att_issues_cnt > 0 {
        badge_map.insert("issues", (att_issues_cnt.to_string(), Some(Tone::Bad)));
    }
    if new_done_cnt > 0 {
        dot_map.insert("issues", Some(Tone::Ok));
    }
    if open_qs_cnt > 0 {
        badge_map.insert("questions", (open_qs_cnt.to_string(), Some(Tone::Bad)));
    }
    if open_docs_cnt > 0 {
        badge_map.insert("docs", (open_docs_cnt.to_string(), Some(Tone::Warn)));
    }

    let mut tab_groups: Vec<(&str, &[(&str, &str)])> = vec![("core", CORE_TABS)];
    if ctx.is_wide() {
        let roles_cnt = read_policy_json(state, "roles")
            .ok()
            .and_then(|v| serde_json::from_value::<RolesDoc>(v).ok())
            .map(|d| d.roles.len());
        let baton_cnt = read_policy_json(state, "baton")
            .ok()
            .and_then(|v| v.get("table").and_then(Value::as_array).map(Vec::len));
        let progs_cnt = read_policy_json(state, "programs")
            .ok()
            .and_then(|v| v.get("programs").and_then(Value::as_object).map(Map::len));
        if let Some(n) = roles_cnt {
            badge_map.insert("roles", (n.to_string(), None));
        }
        if let Some(n) = baton_cnt {
            badge_map.insert("baton", (n.to_string(), None));
        }
        if let Some(n) = progs_cnt {
            badge_map.insert("programs", (n.to_string(), None));
        }
        if let Some(n) = drift_count && n > 0 {
            badge_map.insert("sync", (n.to_string(), Some(Tone::Warn)));
        }
        tab_groups.push(("settings", SETTINGS_TABS));
    }

    let mut tabs = Vec::with_capacity(CORE_TABS.len() + SETTINGS_TABS.len());
    for (group, list) in tab_groups {
        for &(id, label) in list {
            let (b_txt, b_tone) = badge_map
                .get(id)
                .cloned()
                .map(|(t, tone)| (Some(t), tone))
                .unwrap_or((None, None));
            let (has_dot, dot_tone) = match dot_map.get(id) {
                Some(t) => (true, *t),
                None => (false, None),
            };
            tabs.push(UiTabItem {
                id: id.to_string(),
                label: label.to_string(),
                group: group.to_string(),
                badge: b_txt,
                badge_tone: b_tone,
                dot: has_dot,
                dot_tone,
                active: id == ctx.tab,
                action: act_set("tab", json!(id)),
            });
        }
    }

    let body = match ctx.tab.as_str() {
        "issues" => issues_tab::build_issues_tab(&ctx, &cross, &tracking_all, &all_questions),
        "questions" => core_tabs::build_questions_tab(&ctx, &all_questions),
        "agents" => core_tabs::build_agents_tab(&ctx, &cross, &tracking_all, &all_questions),
        "docs" => core_tabs::build_docs_tab(&ctx, &all_docs, &all_questions, &tracking_all),
        "events" => core_tabs::build_events_tab(state, &ctx).await?,
        "roles" => settings_tabs::build_roles_tab(state, &ctx)?,
        "baton" => settings_tabs::build_baton_tab(state, &ctx).await?,
        "programs" => settings_tabs::build_programs_tab(state, &ctx)?,
        "sync" => settings_tabs::build_sync_tab(
            state,
            &ctx,
            sync_status.as_ref(),
            cached_sync.as_ref(),
        )?,
        "security" => settings_tabs::build_security_tab(state, &ctx).await?,
        _ => issues_tab::build_issues_tab(&ctx, &cross, &tracking_all, &all_questions),
    };

    Ok(UiTreeResponse {
        version: SDUI_VERSION,
        tab: ctx.tab,
        viewport: ctx.viewport,
        runtime: ctx.runtime,
        tabs,
        header,
        banners,
        body,
        meta: UiTreeMeta {
            auth,
            sse_url: "/api/v1/events/stream".to_string(),
            last_event_id,
            time: now_iso(),
        },
    })
}

pub(crate) fn mask_finding_match(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with("[redacted]") {
        return trimmed.to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 6 {
        "[redacted]".to_string()
    } else {
        let prefix: String = chars[..3].iter().collect();
        format!("{prefix}***[redacted]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_agent_handles_multibyte_utf8_and_runtime_prefixes() {
        assert_eq!(short_agent(Some("총괄 디자이너")), "총괄 디자이너");
        assert_eq!(short_agent(Some("herdr://wsl/t155")), "wsl/t155");
        assert_eq!(short_agent(Some("PASEO://ws/a1")), "ws/a1");
        assert_eq!(short_agent(Some("   ")), "");
        assert_eq!(short_agent(None), "");
    }

    #[test]
    fn short_doc_label_extracts_ids_and_handles_edge_cases() {
        assert_eq!(
            short_doc_label("C:/Users/<user>/docs/o-mode/mockups/MOCK-006-sidebar-4tabs-dev-ux.html"),
            "MOCK-006"
        );
        assert_eq!(
            short_doc_label(r"C:\Users\<user>\docs\o-mode\decisions\DEC-002-baton-mode.html"),
            "DEC-002"
        );
        assert_eq!(
            short_doc_label("/path/to/repo/docs/o-mode/reports/RPT-003-inquiry-approve.html"),
            "RPT-003"
        );
        assert_eq!(short_doc_label("mock-012"), "MOCK-012");
        assert_eq!(short_doc_label("dec-001.HTML"), "DEC-001");
        assert_eq!(short_doc_label("rpt-7.md"), "RPT-7");
        assert_eq!(
            short_doc_label("/path/to/scratchpad/메시지-나무-설명.html"),
            "메시지-나무-설명"
        );
        assert_eq!(
            short_doc_label("/path/to/very-long-custom-document-name-without-id-prefix.html"),
            "very-long-custom-documen…"
        );
        assert_eq!(short_doc_label("MOCK-123abc.html"), "MOCK-123abc");
        assert_eq!(short_doc_label("   "), "문서");
        assert_eq!(short_doc_label(".html"), "문서");
    }

    #[test]
    fn question_part_id_prefers_non_empty_id_or_key_and_falls_back_to_p_index() {
        assert_eq!(question_part_id(&json!({ "id": "D1" }), 0), "D1");
        assert_eq!(question_part_id(&json!({ "key": "D2" }), 1), "D2");
        assert_eq!(
            question_part_id(&json!({ "id": "  ", "key": " D3 " }), 2),
            "D3"
        );
        assert_eq!(
            question_part_id(&json!({ "text": "색상 테마", "opts": ["라이트", "다크"] }), 0),
            "p1"
        );
        assert_eq!(question_part_id(&json!({ "id": "", "key": null }), 1), "p2");
    }
}
