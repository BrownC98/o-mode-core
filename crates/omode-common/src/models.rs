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
    pub time: String,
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
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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
}
