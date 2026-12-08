use std::collections::BTreeMap;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CommonError;

pub const SUPPORTED_RUNTIMES: [&str; 4] = ["herdr", "paseo", "loom", "orca"];

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn normalize_doc_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub fn is_supported_runtime(runtime: &str) -> bool {
    let lower = runtime.trim().to_ascii_lowercase();
    SUPPORTED_RUNTIMES.iter().any(|r| *r == lower)
}

pub fn normalize_runtime(runtime: &str) -> Result<String, CommonError> {
    let lower = runtime.trim().to_ascii_lowercase();
    if SUPPORTED_RUNTIMES.iter().any(|r| *r == lower) {
        Ok(lower)
    } else {
        Err(CommonError::InvalidRuntimeUri(runtime.trim().to_string()))
    }
}

fn is_valid_uri_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '/' | '\\' | '?' | '#'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedAgentUri {
    pub uri: String,
    pub runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub target: String,
    pub address: String,
}

impl ParsedAgentUri {
    pub fn host(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    pub fn id(&self) -> &str {
        &self.target
    }

    pub fn canonical_uri(&self) -> &str {
        &self.uri
    }
}

pub fn parse_runtime_uri(uri: &str) -> Result<ParsedAgentUri, CommonError> {
    let trimmed = uri.trim();
    let (raw_scheme, body) = trimmed
        .split_once("://")
        .ok_or_else(|| CommonError::InvalidRuntimeUri(trimmed.to_string()))?;
    let runtime = normalize_runtime(raw_scheme)
        .map_err(|_| CommonError::InvalidRuntimeUri(trimmed.to_string()))?;
    if body.is_empty() || !body.split('/').all(is_valid_uri_segment) {
        return Err(CommonError::InvalidRuntimeUri(trimmed.to_string()));
    }
    let (scope, target) = match body.split_once('/') {
        Some((sc, tgt)) => (Some(sc.to_string()), tgt.to_string()),
        None => (None, body.to_string()),
    };
    let canonical = format!("{runtime}://{body}");
    Ok(ParsedAgentUri {
        uri: canonical,
        runtime,
        scope,
        target,
        address: body.to_string(),
    })
}

pub fn format_runtime_uri(
    runtime: &str,
    scope: Option<&str>,
    target: &str,
) -> Result<String, CommonError> {
    let rt = normalize_runtime(runtime)?;
    let trimmed_target = target.trim();
    if trimmed_target.is_empty() || !trimmed_target.split('/').all(is_valid_uri_segment) {
        return Err(CommonError::InvalidRuntimeUri(format!(
            "{rt}://{trimmed_target}"
        )));
    }
    let body = match scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sc) => {
            if !is_valid_uri_segment(sc) {
                return Err(CommonError::InvalidRuntimeUri(format!(
                    "{rt}://{sc}/{trimmed_target}"
                )));
            }
            format!("{sc}/{trimmed_target}")
        }
        None => trimmed_target.to_string(),
    };
    Ok(format!("{rt}://{body}"))
}

pub fn canonicalize_runtime_uri(uri: &str) -> Result<String, CommonError> {
    Ok(parse_runtime_uri(uri)?.uri)
}

pub fn runtime_uri_from_address(runtime: &str, address: &str) -> Result<ParsedAgentUri, CommonError> {
    let rt = normalize_runtime(runtime)?;
    let trimmed = address.trim();
    if trimmed.contains("://") {
        let parsed = parse_runtime_uri(trimmed)?;
        if parsed.runtime != rt {
            return Err(CommonError::InvalidRuntimeUri(trimmed.to_string()));
        }
        return Ok(parsed);
    }
    let normalized = trimmed.replace('\\', "/");
    parse_runtime_uri(&format!("{rt}://{normalized}"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TableCounts {
    pub issues: i64,
    pub todos: i64,
    pub questions: i64,
    pub docs: i64,
    pub doc_answers: i64,
    pub baton_log: i64,
    pub inquiries_seen: i64,
    pub runtime_agents: i64,
    pub events: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub db: String,
    pub journal_mode: String,
    pub foreign_keys: bool,
    pub busy_timeout: i64,
    pub schema_version: i64,
    pub counts: TableCounts,
    #[serde(rename = "dataDir")]
    pub data_dir: String,
    #[serde(rename = "authRequired")]
    pub auth_required: bool,
    #[serde(rename = "writeAuthRequired", default)]
    pub write_auth_required: bool,
    #[serde(rename = "readAuthRequired", default)]
    pub read_auth_required: bool,
    #[serde(default)]
    pub authenticated: bool,
    #[serde(rename = "authMode", default)]
    pub auth_mode: String,
    pub time: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoLiveness {
    Active,
    Errored,
    Stalled,
    UnreportedIdle,
    WaitingHuman,
    Queued,
    Completed,
}

impl TodoLiveness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Errored => "errored",
            Self::Stalled => "stalled",
            Self::UnreportedIdle => "unreported_idle",
            Self::WaitingHuman => "waiting_human",
            Self::Queued => "queued",
            Self::Completed => "completed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CommonError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "errored" => Ok(Self::Errored),
            "stalled" => Ok(Self::Stalled),
            "unreported_idle" => Ok(Self::UnreportedIdle),
            "waiting_human" => Ok(Self::WaitingHuman),
            "queued" => Ok(Self::Queued),
            "completed" => Ok(Self::Completed),
            _ => Err(CommonError::InvalidLiveness(raw.trim().to_string())),
        }
    }
}

impl std::fmt::Display for TodoLiveness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TodoLiveness {
    type Err = CommonError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoStep {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoStepPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<String>,
    #[serde(default, alias = "filesChanged", skip_serializing_if = "Option::is_none")]
    pub files_changed: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

impl TodoEvidence {
    pub fn is_empty(&self) -> bool {
        self.branch.is_none()
            && self.commit.is_none()
            && self.tests.is_none()
            && self.files_changed.is_none()
            && self.url.is_none()
            && self.extra.is_empty()
    }

    pub fn merge(&mut self, patch: TodoEvidence) {
        if patch.branch.is_some() {
            self.branch = patch.branch.filter(|s| !s.trim().is_empty());
        }
        if patch.commit.is_some() {
            self.commit = patch.commit.filter(|s| !s.trim().is_empty());
        }
        if patch.tests.is_some() {
            self.tests = patch.tests.filter(|s| !s.trim().is_empty());
        }
        if patch.files_changed.is_some() {
            self.files_changed = patch.files_changed;
        }
        if patch.url.is_some() {
            self.url = patch.url.filter(|s| !s.trim().is_empty());
        }
        for (k, v) in patch.extra {
            if v.is_null() {
                self.extra.remove(&k);
            } else {
                self.extra.insert(k, v);
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub n: i64,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default = "default_todo_state")]
    pub state: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(
        rename = "progress_note",
        alias = "progressNote",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<TodoStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TodoEvidence>,
    #[serde(
        rename = "last_heartbeat",
        alias = "lastHeartbeat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<TodoLiveness>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_todo_state() -> String {
    "todo".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoWithIssue {
    pub issue: i64,
    pub status: String,
    #[serde(flatten)]
    pub todo: Todo,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_open")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    #[serde(
        rename = "acked_at",
        alias = "ackedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub acked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_done: Option<bool>,
    #[serde(default)]
    pub todos: Vec<Todo>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_open() -> String {
    "open".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IssuesList {
    pub next: i64,
    pub items: Vec<Issue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIssueRequest {
    #[serde(default)]
    pub id: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub closed: Option<String>,
    #[serde(rename = "acked_at", alias = "ackedAt", default)]
    pub acked_at: Option<String>,
    #[serde(default)]
    pub all_done: Option<bool>,
    #[serde(default)]
    pub todos: Vec<TodoInput>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateIssueRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub closed: Option<String>,
    #[serde(rename = "acked_at", alias = "ackedAt", default)]
    pub acked_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoInput {
    #[serde(default)]
    pub n: Option<i64>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub qid: Option<i64>,
    #[serde(default)]
    pub dropped: Option<bool>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub from_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(
        rename = "progress_note",
        alias = "progressNote",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<TodoStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TodoEvidence>,
    #[serde(
        rename = "last_heartbeat",
        alias = "lastHeartbeat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(
        rename = "progress_note",
        alias = "progressNote",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<TodoStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TodoEvidence>,
    #[serde(
        rename = "last_heartbeat",
        alias = "lastHeartbeat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TodoProgressRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(alias = "progressNote", default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<TodoStepPatch>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_steps: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<TodoEvidence>,
    #[serde(alias = "lastHeartbeat", default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: i64,
    #[serde(default = "default_open")]
    pub status: String,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opts: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rec: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_files: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
    #[serde(default)]
    pub created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuestionsList {
    pub next: i64,
    pub items: Vec<Question>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Doc {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<Value>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_answer: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocAnswer {
    pub id: i64,
    pub doc_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocDetail {
    #[serde(flatten)]
    pub doc: Doc,
    pub answers: Vec<DocAnswer>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocsList {
    pub items: Vec<Doc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatonEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(default)]
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InquirySeen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iid: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub o_issue: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InquiriesList {
    pub config: Value,
    pub seen: BTreeMap<String, InquirySeen>,
    pub items: Vec<InquirySeen>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeAgent {
    pub uri: String,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub parent_uri: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default)]
    pub seen_at: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsertAgentRequest {
    pub uri: String,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub parent_uri: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default)]
    pub seen_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: i64,
    pub kind: String,
    pub entity_type: Option<String>,
    pub entity_id: Option<String>,
    pub actor: Option<String>,
    pub payload: Option<Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamEvent {
    pub id: i64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportStats {
    pub issues: i64,
    pub todos: i64,
    pub questions: i64,
    pub docs: i64,
    pub doc_answers: i64,
    pub baton_log: i64,
    pub inquiries_seen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResponse {
    pub ok: bool,
    pub imported: ImportStats,
    pub counts: TableCounts,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HerdrStateSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baton: Option<Value>,
    #[serde(default, alias = "inquiry-intake", skip_serializing_if = "Option::is_none")]
    pub inquiry_intake: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeAgentStats {
    pub total: i64,
    pub active: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenCounts {
    pub issues: i64,
    pub todos: i64,
    pub questions: i64,
    pub docs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubStatusResponse {
    pub ok: bool,
    pub db: String,
    pub journal_mode: String,
    pub schema_version: i64,
    #[serde(rename = "authRequired")]
    pub auth_required: bool,
    pub counts: TableCounts,
    pub open: OpenCounts,
    pub runtimes: BTreeMap<String, RuntimeAgentStats>,
    pub time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossViewIssue {
    #[serde(flatten)]
    pub issue: Issue,
    pub agent_uris: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossViewResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub agents_by_runtime: BTreeMap<String, Vec<RuntimeAgent>>,
    pub open_issues: Vec<CrossViewIssue>,
    pub open_questions: Vec<Question>,
    pub recent_docs: Vec<Doc>,
    pub recent_events: Vec<EventRecord>,
    pub time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTodoSummary {
    pub issue_id: i64,
    pub issue_title: String,
    pub issue_status: String,
    pub todo: Todo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResolveResponse {
    pub parsed: ParsedAgentUri,
    pub registered: bool,
    pub agent: Option<RuntimeAgent>,
    pub assigned_todos: Vec<AgentTodoSummary>,
    pub open_questions: Vec<Question>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub from_uri: String,
    pub to_uri: String,
    #[serde(default)]
    pub issue_id: Option<i64>,
    #[serde(default)]
    pub todo_id: Option<i64>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffResponse {
    pub ok: bool,
    pub event_id: i64,
    pub from: ParsedAgentUri,
    pub to: ParsedAgentUri,
    pub cross_runtime: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub todo_reassigned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<TodoWithIssue>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrackingSummary {
    pub issues_total: usize,
    pub open_issues: usize,
    pub working_count: usize,
    pub remaining_count: usize,
    pub done_count: usize,
    pub ask_count: usize,
    #[serde(default)]
    pub errored_count: usize,
    pub stalled_count: usize,
    pub unreported_idle_count: usize,
    pub untracked_agents_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueTracking {
    pub id: i64,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub created: String,
    pub updated: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    #[serde(
        rename = "acked_at",
        alias = "ackedAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub acked_at: Option<String>,
    pub working_count: usize,
    pub remaining_count: usize,
    pub done_count: usize,
    pub ask_count: usize,
    pub working: Vec<Todo>,
    pub remaining: Vec<Todo>,
    pub done: Vec<Todo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackingAlert {
    pub kind: String,
    pub issue_id: i64,
    pub issue_title: String,
    pub todo_n: i64,
    pub todo_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_sec: Option<i64>,
    pub liveness: TodoLiveness,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackingOverview {
    pub status_filter: String,
    pub stale_sec: i64,
    pub summary: TrackingSummary,
    pub issues: Vec<IssueTracking>,
    #[serde(default)]
    pub errored_todos: Vec<TrackingAlert>,
    pub stalled_todos: Vec<TrackingAlert>,
    pub unreported_idle_todos: Vec<TrackingAlert>,
    pub untracked_agents: Vec<RuntimeAgent>,
    pub time: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookIngestRequest {
    #[serde(
        default,
        alias = "hook_event_name",
        alias = "hookEventName",
        skip_serializing_if = "Option::is_none"
    )]
    pub event: Option<String>,
    #[serde(
        default,
        alias = "provider",
        alias = "cli",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<String>,
    #[serde(
        default,
        alias = "agentUri",
        alias = "uri",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_uri: Option<String>,
    #[serde(
        default,
        alias = "agentAddr",
        alias = "agent",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(
        default,
        alias = "sessionId",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_id: Option<String>,
    #[serde(
        default,
        alias = "issueId",
        alias = "issue",
        skip_serializing_if = "Option::is_none"
    )]
    pub issue_id: Option<Value>,
    #[serde(
        default,
        alias = "todoId",
        alias = "todo",
        alias = "todo_n",
        alias = "todoN",
        skip_serializing_if = "Option::is_none"
    )]
    pub todo_id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(
        default,
        alias = "workspaceRoot",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_root: Option<String>,
    #[serde(
        default,
        alias = "toolName",
        alias = "tool",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_name: Option<String>,
    #[serde(
        default,
        alias = "toolInput",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(
        default,
        alias = "errorDetails",
        alias = "message",
        alias = "lastAssistantMessage",
        skip_serializing_if = "Option::is_none"
    )]
    pub error_details: Option<String>,
    #[serde(
        default,
        alias = "notificationType",
        alias = "type",
        skip_serializing_if = "Option::is_none"
    )]
    pub notification_type: Option<String>,
    #[serde(
        default,
        alias = "subagentType",
        alias = "agentId",
        alias = "agent_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub subagent_type: Option<String>,
    #[serde(
        default,
        alias = "updatedAt",
        alias = "updated_at",
        skip_serializing_if = "Option::is_none"
    )]
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookIngestResponse {
    pub ok: bool,
    pub event_id: i64,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<TodoLiveness>,
    pub todo_updated: bool,
    pub agent_updated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<TodoWithIssue>,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_uri_accepts_four_schemes_and_parses_fields() {
        let herdr_local = parse_runtime_uri("herdr://t101").expect("valid herdr uri");
        assert_eq!(herdr_local.uri, "herdr://t101");
        assert_eq!(herdr_local.runtime, "herdr");
        assert_eq!(herdr_local.scope, None);
        assert_eq!(herdr_local.host(), None);
        assert_eq!(herdr_local.target, "t101");
        assert_eq!(herdr_local.id(), "t101");
        assert_eq!(herdr_local.address, "t101");

        let herdr_wsl = parse_runtime_uri("  HERDR://wsl/t2  ").expect("canonicalized herdr uri");
        assert_eq!(herdr_wsl.uri, "herdr://wsl/t2");
        assert_eq!(herdr_wsl.runtime, "herdr");
        assert_eq!(herdr_wsl.scope.as_deref(), Some("wsl"));
        assert_eq!(herdr_wsl.target, "t2");
        assert_eq!(herdr_wsl.address, "wsl/t2");

        let paseo = parse_runtime_uri("paseo://wsl/a1").expect("valid paseo uri");
        assert_eq!(paseo.runtime, "paseo");
        assert_eq!(paseo.host(), Some("wsl"));
        assert_eq!(paseo.id(), "a1");
        assert_eq!(paseo.address, "wsl/a1");

        let loom = parse_runtime_uri("loom://node-1/agent-7").expect("valid loom uri");
        assert_eq!(loom.runtime, "loom");
        assert_eq!(loom.scope.as_deref(), Some("node-1"));
        assert_eq!(loom.target, "agent-7");

        let orca = parse_runtime_uri("orca://proj/feat/wt-1").expect("valid orca uri");
        assert_eq!(orca.runtime, "orca");
        assert_eq!(orca.scope.as_deref(), Some("proj"));
        assert_eq!(orca.target, "feat/wt-1");
        assert_eq!(orca.address, "proj/feat/wt-1");
    }

    #[test]
    fn runtime_uri_rejects_malformed_and_unknown_inputs() {
        for bad in [
            "",
            "t101",
            "http://example.com",
            "unknown://x",
            "herdr://",
            "herdr:///t1",
            "herdr://t1/",
            "herdr://wsl//t1",
            "herdr://../t1",
            "herdr://wsl/..",
            "herdr://./t1",
            "herdr://has space",
            "paseo://wsl/a1?x=1",
            "loom://n1#frag",
            "orca://a\\b",
        ] {
            assert!(parse_runtime_uri(bad).is_err(), "expected error for: {bad}");
        }
    }

    #[test]
    fn runtime_uri_formatting_and_adapter_helpers() {
        assert!(is_supported_runtime("herdr"));
        assert!(is_supported_runtime("PASEO"));
        assert!(is_supported_runtime("loom"));
        assert!(is_supported_runtime("orca"));
        assert!(!is_supported_runtime("cursor"));

        assert_eq!(
            format_runtime_uri("HERDR", Some("wsl"), "t12").unwrap(),
            "herdr://wsl/t12"
        );
        assert_eq!(
            format_runtime_uri("orca", None, "wt-1").unwrap(),
            "orca://wt-1"
        );
        assert_eq!(
            canonicalize_runtime_uri("  LOOM://n1  ").unwrap(),
            "loom://n1"
        );
        assert!(format_runtime_uri("herdr", Some("bad/scope"), "t1").is_err());
        assert!(format_runtime_uri("invalid", None, "t1").is_err());

        let from_addr = runtime_uri_from_address("herdr", "wsl\\t9").unwrap();
        assert_eq!(from_addr.uri, "herdr://wsl/t9");
        assert_eq!(from_addr.scope.as_deref(), Some("wsl"));
        assert_eq!(from_addr.target, "t9");

        let from_uri = runtime_uri_from_address("paseo", "PASEO://wsl/a1").unwrap();
        assert_eq!(from_uri.uri, "paseo://wsl/a1");

        assert!(runtime_uri_from_address("paseo", "herdr://t1").is_err());
    }

    #[test]
    fn todo_tracking_json_contract_matches_verbatim() {
        let raw = serde_json::json!({
            "n": 1,
            "text": "task title",
            "agent": "herdr://wsl/t12j",
            "state": "doing",
            "phase": "testing",
            "progress_note": "Running Playwright E2E (3/4 passed)",
            "steps": [
                { "id": "s1", "text": "Schema migration", "done": true, "at": "2026-12-08T05:00:00.000Z" },
                { "id": "s2", "text": "Playwright E2E", "done": false, "at": "2026-12-08T05:04:00.000Z" }
            ],
            "summary": "Merged 668e7c98c, live test+prod verified HTTP 200",
            "evidence": {
                "branch": "feat/x",
                "commit": "668e7c98c",
                "tests": "41/41 PASS",
                "files_changed": 5,
                "url": "http://127.0.0.1:47720/doc?p=test"
            },
            "last_heartbeat": "2026-12-08T05:05:10.000Z",
            "liveness": "active"
        });
        let parsed: Todo = serde_json::from_value(raw).expect("parse contract todo");
        assert_eq!(parsed.phase.as_deref(), Some("testing"));
        assert_eq!(
            parsed.progress_note.as_deref(),
            Some("Running Playwright E2E (3/4 passed)")
        );
        assert_eq!(parsed.steps.as_ref().unwrap().len(), 2);
        assert_eq!(
            parsed.evidence.as_ref().unwrap().files_changed,
            Some(5)
        );
        assert_eq!(parsed.liveness, Some(TodoLiveness::Active));

        let serialized = serde_json::to_value(&parsed).expect("serialize todo");
        assert_eq!(serialized["progress_note"], "Running Playwright E2E (3/4 passed)");
        assert_eq!(serialized["last_heartbeat"], "2026-12-08T05:05:10.000Z");
        assert_eq!(serialized["evidence"]["files_changed"], 5);
        assert_eq!(serialized["liveness"], "active");
        assert!(serialized.get("progressNote").is_none());
        assert!(serialized.get("lastHeartbeat").is_none());

        // Minimal legacy todo without tracking fields omits all optional tracking keys
        let legacy: Todo = serde_json::from_value(serde_json::json!({
            "n": 2,
            "text": "legacy",
            "state": "todo",
            "updated": "2026-12-08T00:00:00.000Z"
        }))
        .unwrap();
        let legacy_json = serde_json::to_value(&legacy).unwrap();
        for key in [
            "phase",
            "progress_note",
            "steps",
            "summary",
            "evidence",
            "last_heartbeat",
            "liveness",
        ] {
            assert!(legacy_json.get(key).is_none(), "unexpected key: {key}");
        }

        // Liveness validation
        for valid in [
            "active",
            "errored",
            "stalled",
            "unreported_idle",
            "waiting_human",
            "queued",
            "completed",
        ] {
            assert_eq!(TodoLiveness::parse(valid).unwrap().as_str(), valid);
        }
        assert!(TodoLiveness::parse("unknown_state").is_err());

        // Evidence merge preserves existing fields
        let mut ev = TodoEvidence {
            branch: Some("feat/x".into()),
            files_changed: Some(3),
            ..Default::default()
        };
        ev.merge(TodoEvidence {
            commit: Some("abc1234".into()),
            tests: Some("10/10 PASS".into()),
            ..Default::default()
        });
        assert_eq!(ev.branch.as_deref(), Some("feat/x"));
        assert_eq!(ev.files_changed, Some(3));
        assert_eq!(ev.commit.as_deref(), Some("abc1234"));
        assert_eq!(ev.tests.as_deref(), Some("10/10 PASS"));
    }
}
