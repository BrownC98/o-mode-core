use std::collections::BTreeMap;
use std::sync::OnceLock;

use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CommonError;

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn normalize_doc_path(path: &str) -> String {
    path.replace('\\', "/")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAgentUri {
    pub uri: String,
    pub runtime: String,
}

pub fn parse_runtime_uri(uri: &str) -> Result<ParsedAgentUri, CommonError> {
    static URI_RE: OnceLock<Regex> = OnceLock::new();
    let re = URI_RE.get_or_init(|| {
        Regex::new(r"^(herdr|paseo|loom|orca)://\S+$").expect("valid runtime uri regex")
    });
    let trimmed = uri.trim();
    let caps = re
        .captures(trimmed)
        .ok_or_else(|| CommonError::InvalidRuntimeUri(trimmed.to_string()))?;
    Ok(ParsedAgentUri {
        uri: trimmed.to_string(),
        runtime: caps[1].to_string(),
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_uri_accepts_four_schemes_and_rejects_others() {
        for uri in ["herdr://t101", "paseo://wsl/a1", "loom://n1", "orca://wt-1"] {
            let parsed = parse_runtime_uri(uri).expect("valid uri");
            assert_eq!(parsed.uri, uri);
        }
        assert!(parse_runtime_uri("http://example.com").is_err());
        assert!(parse_runtime_uri("herdr://has space").is_err());
        assert!(parse_runtime_uri("unknown://x").is_err());
    }
}
