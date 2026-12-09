use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use omode_common::{
    AgentResolveResponse, AgentTodoSummary, BatonEntry, CreateIssueRequest, CrossViewIssue,
    CrossViewResponse, Doc, DocAnswer, DocDetail, DocsList, EventRecord, HandoffRequest,
    HandoffResponse, HealthResponse, HerdrStateSnapshot, HookIngestRequest, HookIngestResponse,
    HubStatusResponse, ImportResponse, ImportStats, InquiriesList, InquirySeen, Issue,
    IssueTracking, IssuesList, OpenCounts, Question, QuestionsList, RuntimeAgent,
    RuntimeAgentStats, SUPPORTED_RUNTIMES, StreamEvent, TableCounts, Todo, TodoEvidence,
    TodoInput, TodoLiveness, TodoProgressRequest, TodoStep, TodoStepPatch, TodoWithIssue,
    TrackingAlert, TrackingOverview, TrackingSummary, UpdateIssueRequest, UpsertAgentRequest,
    normalize_doc_path, normalize_runtime, now_iso, parse_runtime_uri, runtime_uri_from_address,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use thiserror::Error;
use tokio::sync::broadcast;

use crate::hooks::{
    clip_text, extract_hook_summary, is_spinner_noise, normalize_hook_event,
    normalize_progress_source, redact_hook_text, telemetry_source_rank,
};

const ISSUE_KNOWN: &[&str] = &[
    "id", "title", "status", "by", "created", "updated", "closed", "acked_at", "ackedAt",
    "allDone", "todos",
];

pub(crate) fn canonical_agent_key(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    const HERDR_PREFIX: &[u8] = b"herdr://";
    let stripped = if s.len() >= HERDR_PREFIX.len()
        && s.as_bytes()[..HERDR_PREFIX.len()].eq_ignore_ascii_case(HERDR_PREFIX)
    {
        s[HERDR_PREFIX.len()..].trim()
    } else {
        s
    };
    stripped.to_ascii_lowercase()
}
const TODO_KNOWN: &[&str] = &[
    "n",
    "text",
    "agent",
    "state",
    "updated",
    "qid",
    "dropped",
    "from",
    "fromState",
    "phase",
    "progress_note",
    "progressNote",
    "steps",
    "summary",
    "evidence",
    "last_heartbeat",
    "lastHeartbeat",
    "liveness",
];
const QUESTION_KNOWN: &[&str] = &[
    "id", "status", "ref", "from", "text", "opts", "rec", "parts", "issue", "todo", "doc",
    "docs", "draftFiles", "answer", "created", "answered",
];
const DOC_KNOWN: &[&str] = &[
    "path", "id", "kind", "title", "state", "version", "open", "author", "owner", "project",
    "checked", "created", "updated", "lastAnswer", "html_content", "htmlContent",
];
const BATON_KNOWN: &[&str] = &[
    "at", "from", "to", "kind", "model", "effort", "reason", "file", "steps",
];
const INQUIRY_KNOWN: &[&str] = &[
    "iid", "status", "reason", "at", "oIssue", "terminal", "title", "labels", "url",
    "attachments",
];

#[derive(Debug, Error)]
pub enum HubError {
    #[error("{message}")]
    Http {
        status: u16,
        code: &'static str,
        message: String,
    },
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl HubError {
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::Http { status: 400, code, message: message.into() }
    }
    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::Http { status: 404, code, message: message.into() }
    }
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::Http { status: 409, code, message: message.into() }
    }
}

const DEFAULT_EVENT_BROADCAST_CAPACITY: usize = 256;

#[derive(Clone)]
pub struct HubDb {
    pool: SqlitePool,
    events_tx: broadcast::Sender<StreamEvent>,
}

fn sha256_json(val: &Value) -> String {
    hex::encode(Sha256::digest(val.to_string().as_bytes()))
}

fn map_to_extra_json(map: &Map<String, Value>) -> Option<String> {
    (!map.is_empty()).then(|| serde_json::to_string(map).ok()).flatten()
}

fn parse_extra_map(raw: Option<String>) -> Map<String, Value> {
    raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn parse_opt_json(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str(&s).ok())
}

fn parse_i64_id(raw: &str, prefix: char, code: &'static str) -> Result<i64, HubError> {
    raw.trim()
        .trim_start_matches(|c: char| c.eq_ignore_ascii_case(&prefix))
        .parse::<i64>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| HubError::bad_request(code, format!("Invalid id: {raw}")))
}

fn pick_extra(obj: &Map<String, Value>, known: &[&str]) -> Option<String> {
    let extra: Map<String, Value> = obj
        .iter()
        .filter(|(k, _)| !known.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    map_to_extra_json(&extra)
}

fn val_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn val_i64(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

fn val_bool_i64(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().map(|x| i64::from(x != 0)),
        _ => None,
    })
}

fn val_json(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).filter(|v| !v.is_null()).map(ToString::to_string)
}

fn validate_issue_status(status: &str) -> Result<(), HubError> {
    if matches!(status, "open" | "closed") {
        Ok(())
    } else {
        Err(HubError::bad_request(
            "invalid_status",
            format!("Invalid issue status: {status} (expected open or closed)"),
        ))
    }
}

fn validate_todo_state(state: &str) -> Result<(), HubError> {
    if matches!(
        state,
        "todo" | "doing" | "done" | "ask" | "wait" | "blocked" | "dropped"
    ) {
        Ok(())
    } else {
        Err(HubError::bad_request(
            "invalid_state",
            format!("Invalid todo state: {state}"),
        ))
    }
}

fn validate_todo_liveness(raw: &str) -> Result<TodoLiveness, HubError> {
    TodoLiveness::parse(raw)
        .map_err(|e| HubError::bad_request("invalid_liveness", e.to_string()))
}

fn opt_trimmed(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn next_step_id(steps: &[TodoStep]) -> String {
    let mut max_num: usize = steps.len();
    for s in steps {
        if let Some(rest) = s.id.strip_prefix('s')
            && let Ok(n) = rest.parse::<usize>()
        {
            max_num = max_num.max(n);
        }
    }
    let mut candidate = max_num + 1;
    loop {
        let id = format!("s{candidate}");
        if !steps.iter().any(|s| s.id == id) {
            return id;
        }
        candidate += 1;
    }
}

fn apply_step_patches(
    existing: Vec<TodoStep>,
    patches: Vec<TodoStepPatch>,
    replace: bool,
    ts: &str,
) -> Result<Vec<TodoStep>, HubError> {
    let mut steps = if replace { Vec::new() } else { existing };
    for patch in patches {
        let patch_id = patch.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let patch_text = patch.text.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let patch_at = patch
            .at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(ts);

        if replace {
            let text = patch_text.ok_or_else(|| {
                HubError::bad_request("invalid_step", "Step text is required")
            })?;
            let id = patch_id
                .map(str::to_string)
                .unwrap_or_else(|| next_step_id(&steps));
            steps.push(TodoStep {
                id,
                text: text.to_string(),
                done: patch.done.unwrap_or(false),
                at: patch_at.to_string(),
            });
            continue;
        }

        let matched_idx = if let Some(pid) = patch_id {
            steps.iter().position(|s| s.id == pid)
        } else if let Some(pt) = patch_text {
            steps
                .iter()
                .position(|s| s.id == pt)
                .or_else(|| {
                    steps
                        .iter()
                        .position(|s| s.text.trim().eq_ignore_ascii_case(pt))
                })
        } else {
            None
        };

        if let Some(idx) = matched_idx {
            if let Some(pt) = patch_text
                && patch_id.is_some()
            {
                steps[idx].text = pt.to_string();
            }
            if let Some(done) = patch.done {
                steps[idx].done = done;
            }
            steps[idx].at = patch_at.to_string();
        } else {
            let text = patch_text.ok_or_else(|| {
                HubError::bad_request("invalid_step", "Step text is required for new step")
            })?;
            let id = patch_id
                .map(str::to_string)
                .unwrap_or_else(|| next_step_id(&steps));
            steps.push(TodoStep {
                id,
                text: text.to_string(),
                done: patch.done.unwrap_or(false),
                at: patch_at.to_string(),
            });
        }
    }
    Ok(steps)
}

fn is_agent_active_status(status: Option<&str>) -> bool {
    matches!(
        status
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("active")
            .to_ascii_lowercase()
            .as_str(),
        "active" | "running" | "busy" | "working"
    )
}

fn is_agent_blocked_status(status: Option<&str>) -> bool {
    matches!(
        status
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "blocked" | "waiting" | "waiting_human"
    )
}

fn is_agent_errored_status(status: Option<&str>) -> bool {
    matches!(
        status
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "error" | "errored" | "failed"
    )
}

fn is_agent_exited_status(status: Option<&str>) -> bool {
    matches!(
        status
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "exited" | "dead" | "finished" | "stopped" | "killed" | "terminated"
    )
}

fn todo_has_waiting_evidence(td: &Todo) -> bool {
    td.evidence
        .as_ref()
        .and_then(|ev| ev.extra.get("waiting"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn todo_phase_is_waiting(td: &Todo) -> bool {
    td.phase
        .as_deref()
        .map(str::trim)
        .is_some_and(|p| p.eq_ignore_ascii_case("waiting"))
}

fn todo_has_error_evidence(td: &Todo) -> bool {
    td.evidence
        .as_ref()
        .and_then(|ev| ev.extra.get("error"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn has_fresh_hook_telemetry(
    ev: Option<&TodoEvidence>,
    now: DateTime<Utc>,
    max_age_sec: i64,
) -> bool {
    let Some(ev) = ev else {
        return false;
    };
    if ev.extra.get("telemetry_source").and_then(Value::as_str) != Some("hook") {
        return false;
    }
    let Some(raw_ts) = ev.extra.get("last_hook_at").and_then(Value::as_str) else {
        return false;
    };
    DateTime::parse_from_rfc3339(raw_ts)
        .ok()
        .is_some_and(|dt| (now - dt.with_timezone(&Utc)).num_seconds() <= max_age_sec)
}

fn parse_opt_id_value(
    val: Option<&Value>,
    prefix: char,
    code: &'static str,
) -> Result<Option<i64>, HubError> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|&v| v > 0)
            .map(Some)
            .ok_or_else(|| HubError::bad_request(code, format!("Invalid id: {n}"))),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(None)
            } else {
                parse_i64_id(s, prefix, code).map(Some)
            }
        }
        Some(other) => Err(HubError::bad_request(code, format!("Invalid id: {other}"))),
    }
}

fn default_baton_cfg() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("on".into(), Value::Bool(false));
    m.insert("models".into(), json!({}));
    m.insert("rules".into(), json!({}));
    m
}

impl HubDb {
    pub async fn connect(db_path: &str) -> Result<Self, HubError> {
        Self::connect_with_broadcast_capacity(db_path, DEFAULT_EVENT_BROADCAST_CAPACITY).await
    }

    pub async fn connect_with_broadcast_capacity(
        db_path: &str,
        broadcast_capacity: usize,
    ) -> Result<Self, HubError> {
        let is_memory = db_path == ":memory:";
        let opts = if is_memory {
            SqliteConnectOptions::new()
                .in_memory(true)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5))
        } else {
            let p = Path::new(db_path);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            SqliteConnectOptions::new()
                .filename(p)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5))
        };

        let pool = SqlitePoolOptions::new()
            .max_connections(if is_memory { 1 } else { 4 })
            .connect_with(opts)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        let (events_tx, _) = broadcast::channel(broadcast_capacity.max(1));
        Ok(Self { pool, events_tx })
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<StreamEvent> {
        self.events_tx.subscribe()
    }

    fn publish_event(&self, ev: StreamEvent) {
        let _ = self.events_tx.send(ev);
    }

    pub async fn record_event(
        &self,
        kind: &str,
        entity_type: Option<&str>,
        entity_id: Option<&str>,
        actor: Option<&str>,
        payload: Option<Value>,
    ) -> Result<StreamEvent, HubError> {
        let mut tx = self.begin_write().await?;
        let ev = Self::log_event_tx(&mut tx, kind, entity_type, entity_id, actor, payload).await?;
        tx.commit().await?;
        self.publish_event(ev.clone());
        Ok(ev)
    }

    async fn begin_write(&self) -> Result<Transaction<'_, Sqlite>, HubError> {
        self.pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(HubError::from)
    }

    fn normalize_runtime_filter(runtime: Option<&str>) -> Result<Option<String>, HubError> {
        match runtime.map(str::trim).filter(|s| !s.is_empty()) {
            Some(r) => Ok(Some(
                normalize_runtime(r).map_err(|_| {
                    HubError::bad_request("invalid_runtime", format!("Unsupported runtime: {r}"))
                })?,
            )),
            None => Ok(None),
        }
    }

    pub async fn get_health(&self, data_dir: &str, auth_required: bool) -> Result<HealthResponse, HubError> {
        let (ok_val,): (i64,) = sqlx::query_as("SELECT 1").fetch_one(&self.pool).await?;
        let (journal,): (String,) = sqlx::query_as("PRAGMA journal_mode").fetch_one(&self.pool).await?;
        let (fk,): (i64,) = sqlx::query_as("PRAGMA foreign_keys").fetch_one(&self.pool).await?;
        let (timeout,): (i64,) = sqlx::query_as("PRAGMA busy_timeout").fetch_one(&self.pool).await?;
        let (schema_version,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(HealthResponse {
            ok: ok_val == 1,
            db: if ok_val == 1 { "ok".into() } else { "error".into() },
            journal_mode: journal.to_ascii_lowercase(),
            foreign_keys: fk == 1,
            busy_timeout: timeout,
            schema_version,
            counts: self.get_counts().await?,
            data_dir: data_dir.to_string(),
            auth_required,
            write_auth_required: auth_required,
            read_auth_required: false,
            authenticated: !auth_required,
            auth_mode: if auth_required {
                "write-only".into()
            } else {
                "none".into()
            },
            time: now_iso(),
        })
    }

    pub async fn get_counts(&self) -> Result<TableCounts, HubError> {
        let r = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM issues) AS issues,
                (SELECT COUNT(*) FROM todos) AS todos,
                (SELECT COUNT(*) FROM questions) AS questions,
                (SELECT COUNT(*) FROM docs) AS docs,
                (SELECT COUNT(*) FROM doc_answers) AS doc_answers,
                (SELECT COUNT(*) FROM baton_log) AS baton_log,
                (SELECT COUNT(*) FROM inquiries_seen) AS inquiries_seen,
                (SELECT COUNT(*) FROM runtime_agents) AS runtime_agents,
                (SELECT COUNT(*) FROM events) AS events",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(TableCounts {
            issues: r.get("issues"),
            todos: r.get("todos"),
            questions: r.get("questions"),
            docs: r.get("docs"),
            doc_answers: r.get("doc_answers"),
            baton_log: r.get("baton_log"),
            inquiries_seen: r.get("inquiries_seen"),
            runtime_agents: r.get("runtime_agents"),
            events: r.get("events"),
        })
    }

    async fn get_meta_tx(tx: &mut Transaction<'_, Sqlite>, key: &str) -> Result<Option<Value>, HubError> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value_json FROM meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
        Ok(row.and_then(|(s,)| serde_json::from_str(&s).ok()))
    }

    async fn set_meta_tx(tx: &mut Transaction<'_, Sqlite>, key: &str, val: &Value) -> Result<(), HubError> {
        sqlx::query(
            "INSERT INTO meta (key, value_json, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(val.to_string())
        .bind(now_iso())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    fn stream_payload_for(kind: &str, payload: Option<Value>) -> Option<Value> {
        match kind {
            "doc.answered" | "question.answered" => payload,
            _ => None,
        }
    }

    async fn log_event_tx(
        tx: &mut Transaction<'_, Sqlite>,
        kind: &str,
        entity_type: Option<&str>,
        entity_id: Option<&str>,
        actor: Option<&str>,
        payload: Option<Value>,
    ) -> Result<StreamEvent, HubError> {
        let created_at = now_iso();
        let payload_str = payload.as_ref().map(|v| v.to_string());
        let res = sqlx::query(
            "INSERT INTO events (kind, entity_type, entity_id, actor, payload_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(kind)
        .bind(entity_type)
        .bind(entity_id)
        .bind(actor)
        .bind(payload_str)
        .bind(&created_at)
        .execute(&mut **tx)
        .await?;
        Ok(StreamEvent {
            id: res.last_insert_rowid(),
            kind: kind.to_string(),
            entity_type: entity_type.map(str::to_string),
            entity_id: entity_id.map(str::to_string),
            payload: Self::stream_payload_for(kind, payload),
            created_at,
        })
    }

    async fn next_id_tx(tx: &mut Transaction<'_, Sqlite>, table: &str, meta_key: &str) -> Result<i64, HubError> {
        let (max_id,): (i64,) = sqlx::query_as(&format!("SELECT COALESCE(MAX(id), 0) FROM {table}"))
            .fetch_one(&mut **tx)
            .await?;
        let from_meta = Self::get_meta_tx(tx, meta_key).await?.and_then(|v| v.as_i64()).unwrap_or(1);
        Ok((max_id + 1).max(from_meta))
    }

    async fn bump_next_meta_tx(tx: &mut Transaction<'_, Sqlite>, meta_key: &str, used_id: i64) -> Result<(), HubError> {
        let cur = Self::get_meta_tx(tx, meta_key).await?.and_then(|v| v.as_i64()).unwrap_or(1);
        Self::set_meta_tx(tx, meta_key, &json!(cur.max(used_id + 1))).await
    }

    pub async fn list_events(&self, limit: i64, kind: Option<&str>) -> Result<Vec<EventRecord>, HubError> {
        let safe_limit = limit.clamp(1, 1000);
        let rows = match kind {
            Some(k) => sqlx::query("SELECT * FROM events WHERE kind = ? ORDER BY id DESC LIMIT ?")
                .bind(k)
                .bind(safe_limit)
                .fetch_all(&self.pool)
                .await?,
            None => sqlx::query("SELECT * FROM events ORDER BY id DESC LIMIT ?")
                .bind(safe_limit)
                .fetch_all(&self.pool)
                .await?,
        };
        Ok(rows
            .into_iter()
            .map(|r| EventRecord {
                id: r.get("id"),
                kind: r.get("kind"),
                entity_type: r.get("entity_type"),
                entity_id: r.get("entity_id"),
                actor: r.get("actor"),
                payload: parse_opt_json(r.get("payload_json")),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    pub async fn list_events_after(
        &self,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<StreamEvent>, HubError> {
        let safe_limit = limit.clamp(1, 1001);
        let rows = sqlx::query(
            "SELECT id, kind, entity_type, entity_id, payload_json, created_at
             FROM events
             WHERE id > ?
             ORDER BY id ASC
             LIMIT ?",
        )
        .bind(after_id)
        .bind(safe_limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let kind: String = r.get("kind");
                let payload = Self::stream_payload_for(&kind, parse_opt_json(r.get("payload_json")));
                StreamEvent {
                    id: r.get("id"),
                    kind,
                    entity_type: r.get("entity_type"),
                    entity_id: r.get("entity_id"),
                    payload,
                    created_at: r.get("created_at"),
                }
            })
            .collect())
    }

    pub async fn latest_event_id(&self) -> Result<i64, HubError> {
        let (max_id,): (i64,) = sqlx::query_as("SELECT COALESCE(MAX(id), 0) FROM events")
            .fetch_one(&self.pool)
            .await?;
        Ok(max_id)
    }

    // ---------- Shared Transactional Upsert Helpers ----------

    async fn upsert_issue_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: i64,
        obj: &Map<String, Value>,
        fallback_ts: Option<&str>,
        preserve_created: bool,
    ) -> Result<(), HubError> {
        let fb = fallback_ts.unwrap_or("");
        let created = val_str(obj, "created").unwrap_or_else(|| fb.to_string());
        let updated = val_str(obj, "updated").unwrap_or_else(|| {
            if fallback_ts.is_some() {
                created.clone()
            } else {
                String::new()
            }
        });
        let status = val_str(obj, "status").unwrap_or_else(|| "open".into());
        let closed = val_str(obj, "closed")
            .or_else(|| (!preserve_created && status == "closed").then(|| fallback_ts.map(str::to_string)).flatten());
        let acked = val_str(obj, "acked_at").or_else(|| val_str(obj, "ackedAt"));
        let sql = if preserve_created {
            "INSERT INTO issues (id, title, status, by_agent, created_at, updated_at, closed_at, acked_at, all_done, extra_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title, status = excluded.status, by_agent = excluded.by_agent,
               created_at = excluded.created_at, updated_at = excluded.updated_at,
               closed_at = excluded.closed_at, acked_at = COALESCE(excluded.acked_at, issues.acked_at),
               all_done = excluded.all_done, extra_json = excluded.extra_json"
        } else {
            "INSERT INTO issues (id, title, status, by_agent, created_at, updated_at, closed_at, acked_at, all_done, extra_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title, status = excluded.status, by_agent = excluded.by_agent,
               updated_at = excluded.updated_at, closed_at = excluded.closed_at,
               acked_at = CASE WHEN excluded.status != 'closed' THEN NULL ELSE COALESCE(excluded.acked_at, issues.acked_at) END,
               all_done = excluded.all_done, extra_json = excluded.extra_json"
        };
        sqlx::query(sql)
            .bind(id)
            .bind(val_str(obj, "title").unwrap_or_default())
            .bind(&status)
            .bind(val_str(obj, "by"))
            .bind(&created)
            .bind(&updated)
            .bind(&closed)
            .bind(&acked)
            .bind(val_bool_i64(obj, "allDone"))
            .bind(pick_extra(obj, ISSUE_KNOWN))
            .execute(&mut **tx)
            .await?;
        Self::bump_next_meta_tx(tx, "issues_next", id).await
    }

    async fn upsert_todo_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        issue_id: i64,
        n: i64,
        obj: &Map<String, Value>,
        fallback_ts: Option<&str>,
    ) -> Result<(), HubError> {
        let fb = fallback_ts.unwrap_or("");
        let progress_note = val_str(obj, "progress_note").or_else(|| val_str(obj, "progressNote"));
        let last_heartbeat =
            val_str(obj, "last_heartbeat").or_else(|| val_str(obj, "lastHeartbeat"));
        let liveness = val_str(obj, "liveness").map(|s| {
            TodoLiveness::parse(&s)
                .map(|l| l.as_str().to_string())
                .unwrap_or(s)
        });
        sqlx::query(
            "INSERT INTO todos (
               issue_id, n, text, agent, state, qid, dropped, from_agent, from_state,
               phase, progress_note, steps_json, summary, evidence_json, last_heartbeat, liveness,
               updated_at, extra_json
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(issue_id, n) DO UPDATE SET
               text = excluded.text, agent = excluded.agent, state = excluded.state,
               qid = excluded.qid, dropped = excluded.dropped, from_agent = excluded.from_agent,
               from_state = excluded.from_state, phase = excluded.phase,
               progress_note = excluded.progress_note, steps_json = excluded.steps_json,
               summary = excluded.summary, evidence_json = excluded.evidence_json,
               last_heartbeat = excluded.last_heartbeat, liveness = excluded.liveness,
               updated_at = excluded.updated_at, extra_json = excluded.extra_json",
        )
        .bind(issue_id)
        .bind(n)
        .bind(val_str(obj, "text").unwrap_or_default())
        .bind(val_str(obj, "agent"))
        .bind(val_str(obj, "state").unwrap_or_else(|| "todo".into()))
        .bind(val_i64(obj, "qid"))
        .bind(val_bool_i64(obj, "dropped"))
        .bind(val_str(obj, "from"))
        .bind(val_str(obj, "fromState"))
        .bind(val_str(obj, "phase"))
        .bind(progress_note)
        .bind(val_json(obj, "steps"))
        .bind(val_str(obj, "summary"))
        .bind(val_json(obj, "evidence"))
        .bind(last_heartbeat)
        .bind(liveness)
        .bind(val_str(obj, "updated").unwrap_or_else(|| fb.to_string()))
        .bind(pick_extra(obj, TODO_KNOWN))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn upsert_question_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: i64,
        obj: &Map<String, Value>,
        fallback_ts: Option<&str>,
    ) -> Result<(), HubError> {
        let fb = fallback_ts.unwrap_or("");
        sqlx::query(
            "INSERT INTO questions (
               id, status, ref, from_agent, text, opts_json, rec, parts_json,
               issue_id, todo_n, doc, docs_json, draft_files_json, answer_json,
               created_at, answered_at, extra_json
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               status = excluded.status, ref = excluded.ref, from_agent = excluded.from_agent,
               text = excluded.text, opts_json = excluded.opts_json, rec = excluded.rec,
               parts_json = excluded.parts_json, issue_id = excluded.issue_id, todo_n = excluded.todo_n,
               doc = excluded.doc, docs_json = excluded.docs_json, draft_files_json = excluded.draft_files_json,
               answer_json = excluded.answer_json, created_at = excluded.created_at,
               answered_at = excluded.answered_at, extra_json = excluded.extra_json",
        )
        .bind(id)
        .bind(val_str(obj, "status").unwrap_or_else(|| "open".into()))
        .bind(val_str(obj, "ref"))
        .bind(val_str(obj, "from"))
        .bind(val_str(obj, "text").unwrap_or_default())
        .bind(val_json(obj, "opts"))
        .bind(val_i64(obj, "rec"))
        .bind(val_json(obj, "parts"))
        .bind(val_i64(obj, "issue"))
        .bind(val_i64(obj, "todo"))
        .bind(val_str(obj, "doc"))
        .bind(val_json(obj, "docs"))
        .bind(val_json(obj, "draftFiles"))
        .bind(val_json(obj, "answer"))
        .bind(val_str(obj, "created").unwrap_or_else(|| fb.to_string()))
        .bind(val_str(obj, "answered"))
        .bind(pick_extra(obj, QUESTION_KNOWN))
        .execute(&mut **tx)
        .await?;
        Self::bump_next_meta_tx(tx, "questions_next", id).await
    }

    async fn upsert_doc_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        doc_path: &str,
        obj: &Map<String, Value>,
        fallback_ts: Option<&str>,
    ) -> Result<bool, HubError> {
        let fb = fallback_ts.unwrap_or("");
        let created = val_str(obj, "created").unwrap_or_else(|| fb.to_string());
        let updated = val_str(obj, "updated").unwrap_or_else(|| {
            if fallback_ts.is_some() {
                created.clone()
            } else {
                String::new()
            }
        });
        let doc_id = val_str(obj, "id");
        let html_content = val_str(obj, "html_content").or_else(|| val_str(obj, "htmlContent"));
        sqlx::query(
            "INSERT INTO docs (
               path, doc_id, kind, title, state, version, open_json,
               author, owner, project, checked_json, created_at, updated_at,
               last_answer_json, extra_json, html_content
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(path) DO UPDATE SET
               doc_id = excluded.doc_id, kind = excluded.kind, title = excluded.title,
               state = excluded.state, version = excluded.version, open_json = excluded.open_json,
               author = excluded.author, owner = excluded.owner, project = excluded.project,
               checked_json = excluded.checked_json, created_at = excluded.created_at,
               updated_at = excluded.updated_at, last_answer_json = excluded.last_answer_json,
               extra_json = excluded.extra_json,
               html_content = COALESCE(excluded.html_content, docs.html_content)",
        )
        .bind(doc_path)
        .bind(&doc_id)
        .bind(val_str(obj, "kind"))
        .bind(val_str(obj, "title"))
        .bind(val_str(obj, "state"))
        .bind(val_i64(obj, "version"))
        .bind(val_json(obj, "open"))
        .bind(val_str(obj, "author"))
        .bind(val_str(obj, "owner"))
        .bind(val_str(obj, "project"))
        .bind(val_json(obj, "checked"))
        .bind(&created)
        .bind(&updated)
        .bind(val_json(obj, "lastAnswer"))
        .bind(pick_extra(obj, DOC_KNOWN))
        .bind(html_content)
        .execute(&mut **tx)
        .await?;

        if let Some(ans) = obj.get("lastAnswer").and_then(|v| v.as_object())
            && val_str(ans, "text").is_some_and(|s| !s.is_empty())
        {
            let (_, inserted) =
                Self::insert_doc_answer_tx(tx, doc_path, doc_id.as_deref(), ans, fallback_ts).await?;
            return Ok(inserted);
        }
        Ok(false)
    }

    async fn upsert_baton_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        obj: &Map<String, Value>,
        fallback_ts: Option<&str>,
    ) -> Result<(SqliteRow, bool), HubError> {
        let at = val_str(obj, "at").unwrap_or_else(|| fallback_ts.unwrap_or("").to_string());
        let from = val_str(obj, "from");
        let to = val_str(obj, "to");
        let kind = val_str(obj, "kind");
        let file = val_str(obj, "file");
        let reason = val_str(obj, "reason");
        let dedup_key = sha256_json(&json!([at, from, to, kind, file, reason]));
        let existed: Option<(i64,)> =
            sqlx::query_as("SELECT 1 FROM baton_log WHERE dedup_key = ? LIMIT 1")
                .bind(&dedup_key)
                .fetch_optional(&mut **tx)
                .await?;
        sqlx::query(
            "INSERT INTO baton_log (at, from_agent, to_agent, kind, model, effort, reason, file, steps_json, extra_json, dedup_key)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(dedup_key) DO UPDATE SET
               model = excluded.model, effort = excluded.effort,
               steps_json = excluded.steps_json, extra_json = excluded.extra_json",
        )
        .bind(&at)
        .bind(&from)
        .bind(&to)
        .bind(&kind)
        .bind(val_str(obj, "model"))
        .bind(val_str(obj, "effort"))
        .bind(&reason)
        .bind(&file)
        .bind(val_json(obj, "steps"))
        .bind(pick_extra(obj, BATON_KNOWN))
        .bind(&dedup_key)
        .execute(&mut **tx)
        .await?;
        let row = sqlx::query("SELECT * FROM baton_log WHERE dedup_key = ?")
            .bind(&dedup_key)
            .fetch_one(&mut **tx)
            .await?;
        Ok((row, existed.is_none()))
    }

    async fn upsert_inquiry_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        iid: &str,
        obj: &Map<String, Value>,
        default_at: Option<String>,
        updated_at: &str,
    ) -> Result<(), HubError> {
        sqlx::query(
            "INSERT INTO inquiries_seen (
               iid, status, reason, at, o_issue, terminal, title,
               labels_json, url, attachments_json, extra_json, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(iid) DO UPDATE SET
               status = excluded.status, reason = excluded.reason, at = excluded.at,
               o_issue = excluded.o_issue, terminal = excluded.terminal, title = excluded.title,
               labels_json = excluded.labels_json, url = excluded.url,
               attachments_json = excluded.attachments_json, extra_json = excluded.extra_json,
               updated_at = excluded.updated_at",
        )
        .bind(iid)
        .bind(val_str(obj, "status").unwrap_or_else(|| "seen".into()))
        .bind(val_str(obj, "reason"))
        .bind(val_str(obj, "at").or(default_at))
        .bind(val_i64(obj, "oIssue"))
        .bind(val_str(obj, "terminal"))
        .bind(val_str(obj, "title"))
        .bind(val_json(obj, "labels"))
        .bind(val_str(obj, "url"))
        .bind(val_json(obj, "attachments"))
        .bind(pick_extra(obj, INQUIRY_KNOWN))
        .bind(updated_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    // ---------- Issues & TODOs ----------

    fn row_to_todo(r: &SqliteRow) -> Todo {
        let mut extra = parse_extra_map(r.get("extra_json"));

        let phase: Option<String> = r
            .get::<Option<String>, _>("phase")
            .or_else(|| extra.remove("phase").and_then(|v| v.as_str().map(str::to_string)));
        let progress_note: Option<String> = r
            .get::<Option<String>, _>("progress_note")
            .or_else(|| {
                extra
                    .remove("progress_note")
                    .or_else(|| extra.remove("progressNote"))
                    .and_then(|v| v.as_str().map(str::to_string))
            });
        let steps: Option<Vec<TodoStep>> = r
            .get::<Option<String>, _>("steps_json")
            .and_then(|s| serde_json::from_str(&s).ok())
            .or_else(|| {
                extra
                    .remove("steps")
                    .and_then(|v| serde_json::from_value(v).ok())
            });
        let summary: Option<String> = r
            .get::<Option<String>, _>("summary")
            .or_else(|| {
                extra
                    .remove("summary")
                    .and_then(|v| v.as_str().map(str::to_string))
            });
        let evidence: Option<TodoEvidence> = r
            .get::<Option<String>, _>("evidence_json")
            .and_then(|s| serde_json::from_str(&s).ok())
            .or_else(|| {
                extra
                    .remove("evidence")
                    .and_then(|v| serde_json::from_value(v).ok())
            });
        let last_heartbeat: Option<String> = r
            .get::<Option<String>, _>("last_heartbeat")
            .or_else(|| {
                extra
                    .remove("last_heartbeat")
                    .or_else(|| extra.remove("lastHeartbeat"))
                    .and_then(|v| v.as_str().map(str::to_string))
            });
        let liveness: Option<TodoLiveness> = r
            .get::<Option<String>, _>("liveness")
            .or_else(|| {
                extra
                    .remove("liveness")
                    .and_then(|v| v.as_str().map(str::to_string))
            })
            .and_then(|s| TodoLiveness::parse(&s).ok());

        // Ensure legacy keys are removed from extra even when normalized columns are populated
        for key in [
            "phase",
            "progress_note",
            "progressNote",
            "steps",
            "summary",
            "evidence",
            "last_heartbeat",
            "lastHeartbeat",
            "liveness",
        ] {
            extra.remove(key);
        }

        Todo {
            n: r.get("n"),
            text: r.get("text"),
            agent: r.get("agent"),
            state: r.get("state"),
            updated: r.get("updated_at"),
            qid: r.get("qid"),
            dropped: r.get::<Option<i64>, _>("dropped").map(|v| v != 0),
            from: r.get("from_agent"),
            from_state: r.get("from_state"),
            phase,
            progress_note,
            steps,
            summary,
            evidence,
            last_heartbeat,
            liveness,
            extra,
        }
    }

    fn row_to_issue(r: &SqliteRow, todos: Vec<Todo>) -> Issue {
        Issue {
            id: r.get("id"),
            title: r.get("title"),
            status: r.get("status"),
            by: r.get("by_agent"),
            created: r.get("created_at"),
            updated: r.get("updated_at"),
            closed: r.get("closed_at"),
            acked_at: r.get("acked_at"),
            all_done: r.get::<Option<i64>, _>("all_done").map(|v| v != 0),
            todos,
            extra: parse_extra_map(r.get("extra_json")),
        }
    }

    async fn settle_issue_tx(tx: &mut Transaction<'_, Sqlite>, issue_id: i64) -> Result<(), HubError> {
        let Some((status,)) = sqlx::query_as::<_, (String,)>("SELECT status FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_optional(&mut **tx)
            .await?
        else {
            return Ok(());
        };
        let states: Vec<(String,)> = sqlx::query_as("SELECT state FROM todos WHERE issue_id = ?")
            .bind(issue_id)
            .fetch_all(&mut **tx)
            .await?;
        if states.is_empty() {
            return Ok(());
        }
        let has_open = states.iter().any(|(s,)| s != "done");
        let ts = now_iso();
        if !has_open && status == "open" {
            sqlx::query("UPDATE issues SET status = 'closed', closed_at = ?, acked_at = NULL, all_done = NULL, updated_at = ? WHERE id = ?")
                .bind(&ts)
                .bind(&ts)
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
        } else if has_open && status == "closed" {
            sqlx::query("UPDATE issues SET status = 'open', closed_at = NULL, acked_at = NULL, all_done = NULL, updated_at = ? WHERE id = ?")
                .bind(&ts)
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
        } else {
            sqlx::query("UPDATE issues SET all_done = NULL WHERE id = ?")
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }

    async fn list_issues_tx(
        tx: &mut Transaction<'_, Sqlite>,
        status: Option<&str>,
    ) -> Result<IssuesList, HubError> {
        let issue_rows = match status {
            Some(s) => sqlx::query("SELECT * FROM issues WHERE status = ? ORDER BY id ASC")
                .bind(s)
                .fetch_all(&mut **tx)
                .await?,
            None => sqlx::query("SELECT * FROM issues ORDER BY id ASC")
                .fetch_all(&mut **tx)
                .await?,
        };
        let todo_rows = sqlx::query("SELECT * FROM todos ORDER BY issue_id ASC, n ASC")
            .fetch_all(&mut **tx)
            .await?;
        let mut todo_map: HashMap<i64, Vec<Todo>> = HashMap::new();
        for tr in &todo_rows {
            todo_map.entry(tr.get("issue_id")).or_default().push(Self::row_to_todo(tr));
        }
        let items = issue_rows
            .iter()
            .map(|r| Self::row_to_issue(r, todo_map.remove(&r.get("id")).unwrap_or_default()))
            .collect();
        let next = Self::next_id_tx(tx, "issues", "issues_next").await?;
        Ok(IssuesList { next, items })
    }

    pub async fn list_issues(&self, status: Option<&str>) -> Result<IssuesList, HubError> {
        let mut tx = self.pool.begin().await?;
        let list = Self::list_issues_tx(&mut tx, status).await?;
        tx.commit().await?;
        Ok(list)
    }

    pub async fn get_issue(&self, raw_id: &str) -> Result<Option<Issue>, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_issue_id")?;
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query("SELECT * FROM issues WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let todos = sqlx::query("SELECT * FROM todos WHERE issue_id = ? ORDER BY n ASC")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(Self::row_to_todo)
            .collect();
        tx.commit().await?;
        Ok(Some(Self::row_to_issue(&row, todos)))
    }

    pub async fn create_issue(&self, input: CreateIssueRequest) -> Result<Issue, HubError> {
        if input.title.trim().is_empty() {
            return Err(HubError::bad_request("missing_title", "Issue title is required"));
        }
        if let Some(ref st) = input.status {
            validate_issue_status(st)?;
        }
        for td in &input.todos {
            if let Some(ref st) = td.state {
                validate_todo_state(st)?;
            }
            if let Some(ref liv) = td.liveness {
                validate_todo_liveness(liv)?;
            }
        }
        let mut tx = self.begin_write().await?;
        let id = match input.id {
            Some(v) if v > 0 => v,
            Some(_) => return Err(HubError::bad_request("invalid_issue_id", "Issue id must be positive")),
            None => Self::next_id_tx(&mut tx, "issues", "issues_next").await?,
        };
        let ts = now_iso();
        let val = serde_json::to_value(&input)?;
        let obj = val.as_object().cloned().unwrap_or_default();
        Self::upsert_issue_row_tx(&mut tx, id, &obj, Some(&ts), false).await?;

        for td in &input.todos {
            let n = match td.n {
                Some(v) if v > 0 => v,
                _ => {
                    let (m,): (i64,) = sqlx::query_as("SELECT COALESCE(MAX(n), 0) FROM todos WHERE issue_id = ?")
                        .bind(id)
                        .fetch_one(&mut *tx)
                        .await?;
                    m + 1
                }
            };
            let td_val = serde_json::to_value(td)?;
            Self::upsert_todo_row_tx(&mut tx, id, n, td_val.as_object().unwrap(), Some(&ts)).await?;
        }
        if !input.todos.is_empty() {
            Self::settle_issue_tx(&mut tx, id).await?;
        }
        let ev = Self::log_event_tx(
            &mut tx,
            "issue.upsert",
            Some("issue"),
            Some(&id.to_string()),
            input.by.as_deref(),
            Some(json!({ "title": input.title, "status": input.status.as_deref().unwrap_or("open") })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        self.get_issue(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))
    }

    pub async fn update_issue(&self, raw_id: &str, patch: UpdateIssueRequest) -> Result<Issue, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_issue_id")?;
        if let Some(ref st) = patch.status {
            validate_issue_status(st)?;
        }
        if let Some(ref title) = patch.title
            && title.trim().is_empty()
        {
            return Err(HubError::bad_request("missing_title", "Issue title cannot be empty"));
        }
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query("SELECT * FROM issues WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))?;

        let ts = now_iso();
        let old_status: String = existing.get("status");
        let next_status = patch.status.clone().unwrap_or_else(|| old_status.clone());
        let next_title = patch.title.clone().unwrap_or_else(|| existing.get("title"));
        let next_by = patch.by.clone().or_else(|| existing.get("by_agent"));
        let next_closed = if next_status == "closed" && old_status != "closed" {
            Some(patch.closed.clone().unwrap_or_else(|| ts.clone()))
        } else if next_status == "open" {
            None
        } else {
            existing.get("closed_at")
        };
        let next_acked: Option<String> = if next_status == "closed" && old_status != "closed" {
            patch.acked_at.clone()
        } else if next_status == "open" {
            None
        } else {
            patch.acked_at.clone().or_else(|| existing.get("acked_at"))
        };

        sqlx::query("UPDATE issues SET title = ?, status = ?, by_agent = ?, updated_at = ?, closed_at = ?, acked_at = ? WHERE id = ?")
            .bind(&next_title)
            .bind(&next_status)
            .bind(&next_by)
            .bind(&ts)
            .bind(&next_closed)
            .bind(&next_acked)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if patch.status.as_deref() == Some("closed") {
            sqlx::query("UPDATE todos SET state = 'done', dropped = 1, updated_at = ? WHERE issue_id = ? AND state != 'done'")
                .bind(&ts)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let ev = Self::log_event_tx(&mut tx, "issue.update", Some("issue"), Some(&id.to_string()), patch.by.as_deref(), serde_json::to_value(&patch).ok()).await?;
        tx.commit().await?;
        self.publish_event(ev);
        self.get_issue(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))
    }

    pub async fn ack_issue(&self, raw_id: &str, actor: Option<&str>) -> Result<Issue, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_issue_id")?;
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query("SELECT id, acked_at FROM issues WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))?;
        let already_acked = existing
            .get::<Option<String>, _>("acked_at")
            .filter(|s| !s.trim().is_empty());
        if already_acked.is_none() {
            let ts = now_iso();
            sqlx::query("UPDATE issues SET acked_at = ? WHERE id = ?")
                .bind(&ts)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            let ev = Self::log_event_tx(
                &mut tx,
                "issue.ack",
                Some("issue"),
                Some(&id.to_string()),
                actor,
                Some(json!({ "acked_at": ts })),
            )
            .await?;
            tx.commit().await?;
            self.publish_event(ev);
        } else {
            tx.rollback().await?;
        }
        self.get_issue(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))
    }

    async fn demote_same_agent_doing_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        issue_id: i64,
        keep_n: i64,
        agent: Option<&str>,
        ts: &str,
    ) -> Result<usize, HubError> {
        let key = canonical_agent_key(agent);
        if key.is_empty() {
            return Ok(0);
        }
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT n, agent FROM todos WHERE issue_id = ? AND n != ? AND state = 'doing' AND agent IS NOT NULL",
        )
        .bind(issue_id)
        .bind(keep_n)
        .fetch_all(&mut **tx)
        .await?;
        let mut demoted = 0usize;
        for (other_n, other_agent) in rows {
            if canonical_agent_key(other_agent.as_deref()) == key {
                sqlx::query(
                    "UPDATE todos SET state = 'todo', liveness = 'queued', updated_at = ? WHERE issue_id = ? AND n = ?",
                )
                .bind(ts)
                .bind(issue_id)
                .bind(other_n)
                .execute(&mut **tx)
                .await?;
                demoted += 1;
            }
        }
        Ok(demoted)
    }

    pub async fn upsert_todo(
        &self,
        raw_issue: &str,
        raw_todo: Option<&str>,
        mut input: TodoInput,
    ) -> Result<TodoWithIssue, HubError> {
        let issue_id = parse_i64_id(raw_issue, '#', "invalid_issue_id")?;
        if let Some(t) = raw_todo {
            input.n = Some(parse_i64_id(t, '#', "invalid_todo_id")?);
        }
        if input.text.as_deref().unwrap_or("").trim().is_empty() {
            return Err(HubError::bad_request("missing_text", "Todo text is required"));
        }
        if let Some(ref st) = input.state {
            validate_todo_state(st)?;
        }
        if let Some(ref liv) = input.liveness {
            validate_todo_liveness(liv)?;
        }
        let mut tx = self.begin_write().await?;
        if sqlx::query_as::<_, (i64,)>("SELECT id FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
        {
            return Err(HubError::not_found("issue_not_found", format!("Issue #{issue_id} not found")));
        }
        let n = match input.n {
            Some(v) if v > 0 => v,
            Some(_) => return Err(HubError::bad_request("invalid_todo_id", "Todo number must be positive")),
            None => {
                let (m,): (i64,) = sqlx::query_as("SELECT COALESCE(MAX(n), 0) FROM todos WHERE issue_id = ?")
                    .bind(issue_id)
                    .fetch_one(&mut *tx)
                    .await?;
                m + 1
            }
        };
        let ts = input.updated.clone().unwrap_or_else(now_iso);
        let val = serde_json::to_value(&input)?;
        Self::upsert_todo_row_tx(&mut tx, issue_id, n, val.as_object().unwrap(), Some(&ts)).await?;
        let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(n)
            .fetch_one(&mut *tx)
            .await?;
        let todo = Self::row_to_todo(&row);
        if todo.state == "doing" && todo.agent.is_some() {
            Self::demote_same_agent_doing_tx(&mut tx, issue_id, n, todo.agent.as_deref(), &ts).await?;
        }
        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;
        Self::settle_issue_tx(&mut tx, issue_id).await?;
        let (status,): (String,) = sqlx::query_as("SELECT status FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_one(&mut *tx)
            .await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "todo.upsert",
            Some("todo"),
            Some(&format!("{issue_id}/{n}")),
            todo.agent.as_deref(),
            Some(json!({ "text": todo.text, "state": todo.state })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(TodoWithIssue { issue: issue_id, status, todo })
    }

    pub async fn update_todo(&self, raw_issue: &str, raw_todo: &str, patch: Value) -> Result<TodoWithIssue, HubError> {
        let issue_id = parse_i64_id(raw_issue, '#', "invalid_issue_id")?;
        let todo_n = parse_i64_id(raw_todo, '#', "invalid_todo_id")?;
        let obj = patch
            .as_object()
            .ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        if let Some(v) = obj.get("text")
            && v.as_str().map(str::trim).unwrap_or("").is_empty()
        {
            return Err(HubError::bad_request("missing_text", "Todo text cannot be empty"));
        }
        if let Some(st) = val_str(obj, "state") {
            validate_todo_state(&st)?;
        }
        let parsed_liveness_patch = match obj.get("liveness") {
            Some(Value::Null) => Some(None),
            Some(Value::String(s)) => {
                if s.trim().is_empty() {
                    Some(None)
                } else {
                    Some(Some(validate_todo_liveness(s)?))
                }
            }
            Some(_) => {
                return Err(HubError::bad_request(
                    "invalid_liveness",
                    "liveness must be a string or null",
                ));
            }
            None => None,
        };
        let parsed_steps_patch: Option<Option<Vec<TodoStep>>> = match obj.get("steps") {
            Some(Value::Null) => Some(None),
            Some(val) => {
                let parsed: Vec<TodoStep> = serde_json::from_value(val.clone()).map_err(|e| {
                    HubError::bad_request("invalid_steps", format!("Invalid steps array: {e}"))
                })?;
                Some(Some(parsed))
            }
            None => None,
        };
        let parsed_evidence_patch: Option<Option<TodoEvidence>> = match obj.get("evidence") {
            Some(Value::Null) => Some(None),
            Some(val) => {
                if !val.is_object() {
                    return Err(HubError::bad_request(
                        "invalid_evidence",
                        "evidence must be an object or null",
                    ));
                }
                let parsed: TodoEvidence = serde_json::from_value(val.clone()).map_err(|e| {
                    HubError::bad_request("invalid_evidence", format!("Invalid evidence: {e}"))
                })?;
                Some(Some(parsed))
            }
            None => None,
        };

        let mut tx = self.begin_write().await?;
        let existing_row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("todo_not_found", format!("Todo #{issue_id}/{todo_n} not found")))?;
        let existing = Self::row_to_todo(&existing_row);

        let ts = now_iso();
        let next_text: String = if obj.contains_key("text") {
            val_str(obj, "text").unwrap_or_default()
        } else {
            existing.text
        };
        let next_agent: Option<String> = if obj.contains_key("agent") {
            val_str(obj, "agent")
        } else {
            existing.agent
        };
        let next_state: String = if obj.contains_key("state") {
            val_str(obj, "state").unwrap_or(existing.state)
        } else {
            existing.state
        };
        let next_qid: Option<i64> = if obj.contains_key("qid") {
            val_i64(obj, "qid")
        } else {
            existing.qid
        };
        let next_dropped: Option<i64> = if obj.contains_key("dropped") {
            val_bool_i64(obj, "dropped")
        } else {
            existing.dropped.map(i64::from)
        };
        let next_from: Option<String> = if obj.contains_key("from") {
            val_str(obj, "from")
        } else {
            existing.from
        };
        let next_from_state: Option<String> = if obj.contains_key("fromState") {
            val_str(obj, "fromState")
        } else {
            existing.from_state
        };
        let next_phase: Option<String> = if obj.contains_key("phase") {
            opt_trimmed(val_str(obj, "phase"))
        } else {
            existing.phase
        };
        let next_progress_note: Option<String> =
            if obj.contains_key("progress_note") || obj.contains_key("progressNote") {
                opt_trimmed(
                    val_str(obj, "progress_note").or_else(|| val_str(obj, "progressNote")),
                )
            } else {
                existing.progress_note
            };
        let next_steps: Option<Vec<TodoStep>> = match parsed_steps_patch {
            Some(v) => v,
            None => existing.steps,
        };
        let next_summary: Option<String> = if obj.contains_key("summary") {
            opt_trimmed(val_str(obj, "summary"))
        } else {
            existing.summary
        };
        let next_evidence: Option<TodoEvidence> = match parsed_evidence_patch {
            Some(None) => None,
            Some(Some(patch_ev)) => {
                let mut merged = existing.evidence.unwrap_or_default();
                merged.merge(patch_ev);
                (!merged.is_empty()).then_some(merged)
            }
            None => existing.evidence,
        };
        let next_heartbeat: Option<String> =
            if obj.contains_key("last_heartbeat") || obj.contains_key("lastHeartbeat") {
                opt_trimmed(
                    val_str(obj, "last_heartbeat").or_else(|| val_str(obj, "lastHeartbeat")),
                )
            } else {
                existing.last_heartbeat
            };
        let next_liveness: Option<TodoLiveness> = match parsed_liveness_patch {
            Some(v) => v,
            None => {
                if obj.contains_key("state") && next_state == "done" {
                    Some(TodoLiveness::Completed)
                } else {
                    existing.liveness
                }
            }
        };

        let mut extra = existing.extra;
        for (k, v) in obj {
            if !TODO_KNOWN.contains(&k.as_str()) {
                if v.is_null() {
                    extra.remove(k);
                } else {
                    extra.insert(k.clone(), v.clone());
                }
            }
        }
        let steps_json = next_steps
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let evidence_json = next_evidence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        sqlx::query(
            "UPDATE todos SET
               text = ?, agent = ?, state = ?, qid = ?, dropped = ?, from_agent = ?, from_state = ?,
               phase = ?, progress_note = ?, steps_json = ?, summary = ?, evidence_json = ?,
               last_heartbeat = ?, liveness = ?, updated_at = ?, extra_json = ?
             WHERE issue_id = ? AND n = ?",
        )
        .bind(&next_text)
        .bind(&next_agent)
        .bind(&next_state)
        .bind(next_qid)
        .bind(next_dropped)
        .bind(&next_from)
        .bind(&next_from_state)
        .bind(&next_phase)
        .bind(&next_progress_note)
        .bind(&steps_json)
        .bind(&next_summary)
        .bind(&evidence_json)
        .bind(&next_heartbeat)
        .bind(next_liveness.map(|l| l.as_str().to_string()))
        .bind(&ts)
        .bind(map_to_extra_json(&extra))
        .bind(issue_id)
        .bind(todo_n)
        .execute(&mut *tx)
        .await?;
        if next_state == "doing"
            && next_agent.is_some()
            && (obj.contains_key("state") || obj.contains_key("agent"))
        {
            Self::demote_same_agent_doing_tx(&mut tx, issue_id, todo_n, next_agent.as_deref(), &ts)
                .await?;
        }
        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;
        Self::settle_issue_tx(&mut tx, issue_id).await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "todo.update",
            Some("todo"),
            Some(&format!("{issue_id}/{todo_n}")),
            next_agent.as_deref(),
            Some(patch),
        )
        .await?;
        let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_one(&mut *tx)
            .await?;
        let (status,): (String,) = sqlx::query_as("SELECT status FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(TodoWithIssue { issue: issue_id, status, todo: Self::row_to_todo(&row) })
    }

    pub async fn record_todo_progress(
        &self,
        raw_issue: &str,
        raw_todo: &str,
        req: TodoProgressRequest,
    ) -> Result<TodoWithIssue, HubError> {
        let issue_id = parse_i64_id(raw_issue, '#', "invalid_issue_id")?;
        let todo_n = parse_i64_id(raw_todo, '#', "invalid_todo_id")?;
        if let Some(ref st) = req.state {
            validate_todo_state(st)?;
        }
        let parsed_liveness = match req.liveness.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(validate_todo_liveness(raw)?),
            _ => None,
        };
        let source = normalize_progress_source(req.source.as_deref()).ok_or_else(|| {
            HubError::bad_request(
                "invalid_source",
                format!(
                    "Invalid telemetry source: '{}' (expected hook, push, or passive)",
                    req.source.as_deref().unwrap_or("")
                ),
            )
        })?;
        let incoming_rank = telemetry_source_rank(Some(source));
        let is_passive = source == "passive";

        let mut tx = self.begin_write().await?;
        let existing_row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                HubError::not_found(
                    "todo_not_found",
                    format!("Todo #{issue_id}/{todo_n} not found"),
                )
            })?;
        let existing = Self::row_to_todo(&existing_row);
        let ts = now_iso();
        let now = Utc::now();
        let fresh_hook = has_fresh_hook_telemetry(existing.evidence.as_ref(), now, 300);

        let next_state = req.state.clone().unwrap_or_else(|| existing.state.clone());
        let next_phase = if req.phase.is_some() {
            opt_trimmed(req.phase.clone())
        } else {
            existing.phase.clone()
        };

        let existing_note_rank = if existing.progress_note.is_some() {
            let note_src = existing
                .evidence
                .as_ref()
                .and_then(|e| e.extra.get("note_source"))
                .and_then(Value::as_str);
            if note_src.is_some() {
                telemetry_source_rank(note_src)
            } else {
                2
            }
        } else {
            0
        };
        let mut note_updated = false;
        let next_progress_note = if req.progress_note.is_some() {
            let candidate = opt_trimmed(req.progress_note.clone());
            if is_passive {
                if candidate.as_deref().is_some_and(is_spinner_noise) {
                    existing.progress_note.clone()
                } else if existing.progress_note.is_none() || incoming_rank >= existing_note_rank {
                    note_updated = true;
                    candidate
                } else {
                    existing.progress_note.clone()
                }
            } else {
                note_updated = true;
                candidate
            }
        } else {
            existing.progress_note.clone()
        };

        let next_summary = if req.summary.is_some() {
            opt_trimmed(req.summary.clone())
        } else {
            existing.summary.clone()
        };

        let replace_steps = req.replace_steps.unwrap_or(false);
        let next_steps = match req.steps {
            Some(patches) => {
                if patches.is_empty() && !replace_steps {
                    existing.steps.clone()
                } else {
                    let merged = apply_step_patches(
                        existing.steps.clone().unwrap_or_default(),
                        patches,
                        replace_steps,
                        &ts,
                    )?;
                    if merged.is_empty() && replace_steps {
                        None
                    } else {
                        Some(merged)
                    }
                }
            }
            None => existing.steps.clone(),
        };

        let passive_blocked_by_hook = is_passive && fresh_hook;
        let next_liveness = if passive_blocked_by_hook {
            existing.liveness
        } else if let Some(liv) = parsed_liveness {
            Some(liv)
        } else if req.state.is_some() {
            match next_state.as_str() {
                "done" | "dropped" => Some(TodoLiveness::Completed),
                "ask" | "wait" | "blocked" => Some(TodoLiveness::WaitingHuman),
                "todo" => Some(TodoLiveness::Queued),
                "doing" => Some(TodoLiveness::Active),
                _ => existing.liveness,
            }
        } else if next_state == "doing" {
            if is_passive && existing.liveness == Some(TodoLiveness::Errored) {
                existing.liveness
            } else {
                Some(TodoLiveness::Active)
            }
        } else {
            existing.liveness
        };

        let next_heartbeat = if let Some(hb) = opt_trimmed(req.last_heartbeat.clone()) {
            Some(hb)
        } else if matches!(
            parsed_liveness,
            Some(TodoLiveness::Stalled | TodoLiveness::UnreportedIdle | TodoLiveness::Errored)
        ) || passive_blocked_by_hook
            || (is_passive && existing.liveness == Some(TodoLiveness::Errored))
        {
            existing.last_heartbeat.clone()
        } else {
            Some(ts.clone())
        };

        let incoming_sets_error = req.evidence.as_ref().is_some_and(|ev| {
            ev.extra.contains_key("error") || ev.extra.contains_key("error_reason")
        });
        let mut merged_ev = existing.evidence.clone().unwrap_or_default();
        if let Some(patch_ev) = req.evidence {
            merged_ev.merge(patch_ev);
        }
        if next_liveness == Some(TodoLiveness::Active) && !incoming_sets_error && !is_passive {
            merged_ev.extra.remove("error");
            merged_ev.extra.remove("error_reason");
        }
        if req.source.is_some() || note_updated {
            let existing_tel_rank = telemetry_source_rank(
                merged_ev
                    .extra
                    .get("telemetry_source")
                    .and_then(Value::as_str),
            );
            if incoming_rank >= existing_tel_rank || !is_passive {
                merged_ev
                    .extra
                    .insert("telemetry_source".to_string(), json!(source));
            }
        }
        if note_updated && (req.source.is_some() || merged_ev.extra.contains_key("note_source") || !is_passive) {
            merged_ev
                .extra
                .insert("note_source".to_string(), json!(source));
        }
        let next_evidence = (!merged_ev.is_empty()).then_some(merged_ev);

        let steps_json = next_steps
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let evidence_json = next_evidence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        sqlx::query(
            "UPDATE todos SET
               state = ?, phase = ?, progress_note = ?, steps_json = ?, summary = ?,
               evidence_json = ?, last_heartbeat = ?, liveness = ?, updated_at = ?, extra_json = ?
             WHERE issue_id = ? AND n = ?",
        )
        .bind(&next_state)
        .bind(&next_phase)
        .bind(&next_progress_note)
        .bind(&steps_json)
        .bind(&next_summary)
        .bind(&evidence_json)
        .bind(&next_heartbeat)
        .bind(next_liveness.map(|l| l.as_str().to_string()))
        .bind(&ts)
        .bind(map_to_extra_json(&existing.extra))
        .bind(issue_id)
        .bind(todo_n)
        .execute(&mut *tx)
        .await?;

        if !is_passive && req.state.as_deref() == Some("doing") && existing.agent.is_some() {
            Self::demote_same_agent_doing_tx(
                &mut tx,
                issue_id,
                todo_n,
                existing.agent.as_deref(),
                &ts,
            )
            .await?;
        }

        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;

        if req.state.is_some() {
            Self::settle_issue_tx(&mut tx, issue_id).await?;
        }

        let ev = Self::log_event_tx(
            &mut tx,
            "todo.progress",
            Some("todo"),
            Some(&format!("{issue_id}/{todo_n}")),
            existing.agent.as_deref(),
            Some(json!({
                "state": next_state,
                "phase": next_phase,
                "progress_note": next_progress_note,
                "liveness": next_liveness.map(|l| l.as_str()),
                "summary": next_summary,
                "source": source,
            })),
        )
        .await?;

        let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_one(&mut *tx)
            .await?;
        let (status,): (String,) = sqlx::query_as("SELECT status FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(TodoWithIssue {
            issue: issue_id,
            status,
            todo: Self::row_to_todo(&row),
        })
    }

    pub async fn ingest_hook(&self, req: HookIngestRequest) -> Result<HookIngestResponse, HubError> {
        let raw_event = req.event.as_deref().unwrap_or("");
        let canonical_event = normalize_hook_event(raw_event).ok_or_else(|| {
            HubError::bad_request(
                "invalid_hook_event",
                format!("Unsupported hook event: '{raw_event}'"),
            )
        })?;
        let explicit_issue_id = parse_opt_id_value(req.issue_id.as_ref(), '#', "invalid_issue_id")?;
        let explicit_todo_id = parse_opt_id_value(req.todo_id.as_ref(), '#', "invalid_todo_id")?;
        if explicit_todo_id.is_some() && explicit_issue_id.is_none() {
            return Err(HubError::bad_request(
                "missing_issue_id",
                "todo_id requires issue_id",
            ));
        }

        let rt_hint = Self::normalize_runtime_filter(req.runtime.as_deref())?;
        let (resolved_uri, raw_agent_addr) =
            if let Some(uri_raw) = opt_trimmed(req.agent_uri.clone()) {
                let parsed = parse_runtime_uri(&uri_raw)
                    .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
                (Some(parsed.uri), Some(parsed.address))
            } else if let Some(ag_raw) = opt_trimmed(req.agent_addr.clone()) {
                if ag_raw.contains("://") {
                    let parsed = parse_runtime_uri(&ag_raw)
                        .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
                    (Some(parsed.uri), Some(parsed.address))
                } else {
                    let rt = rt_hint.as_deref().unwrap_or("herdr");
                    let parsed = runtime_uri_from_address(rt, &ag_raw)
                        .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
                    (Some(parsed.uri), Some(ag_raw))
                }
            } else {
                (None, None)
            };

        let ts = opt_trimmed(req.timestamp.clone()).unwrap_or_else(now_iso);
        let cli_source = opt_trimmed(req.source.clone())
            .map(|s| clip_text(&s.to_ascii_lowercase(), 40))
            .filter(|s| !s.is_empty());
        let subagent_type = opt_trimmed(req.subagent_type.clone())
            .map(|s| clip_text(&redact_hook_text(&s), 80))
            .filter(|s| !s.is_empty());
        let is_subagent = subagent_type.is_some();
        let session_id = opt_trimmed(req.session_id.clone())
            .map(|s| clip_text(&redact_hook_text(&s), 120))
            .filter(|s| !s.is_empty());
        let summary = extract_hook_summary(canonical_event, &req);
        let tool_name = summary.tool.clone();
        let action_text = (!summary.action.trim().is_empty()).then(|| summary.action.clone());
        let redacted_error = summary.error.clone();

        let mut tx = self.begin_write().await?;

        // 1. Refresh matching runtime_agents row if registered
        let mut matched_agent: Option<RuntimeAgent> = None;
        if let Some(ref uri) = resolved_uri
            && let Some(row) = sqlx::query("SELECT * FROM runtime_agents WHERE uri = ?")
                .bind(uri)
                .fetch_optional(&mut *tx)
                .await?
        {
            matched_agent = Some(Self::row_to_agent(&row));
        }
        if matched_agent.is_none()
            && let Some(ref addr) = raw_agent_addr
            && let Some(row) = sqlx::query(
                "SELECT * FROM runtime_agents
                 WHERE address = ?
                 ORDER BY CASE WHEN runtime = 'herdr' THEN 0 ELSE 1 END, updated_at DESC
                 LIMIT 1",
            )
            .bind(addr)
            .fetch_optional(&mut *tx)
            .await?
        {
            matched_agent = Some(Self::row_to_agent(&row));
        }

        let effective_uri = matched_agent
            .as_ref()
            .map(|a| a.uri.clone())
            .or_else(|| resolved_uri.clone());

        let mut agent_updated = false;
        if let Some(ref ag) = matched_agent {
            let next_agent_status = if is_subagent {
                ag.status.clone()
            } else {
                match canonical_event {
                    "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "UserPromptSubmit"
                    | "SessionStart" => Some("working".to_string()),
                    "StopFailure" => Some("errored".to_string()),
                    "Stop" | "StopCancelled" => Some("idle".to_string()),
                    "SessionEnd" => Some("exited".to_string()),
                    "Notification" => {
                        if summary.notification_is_idle {
                            Some("idle".to_string())
                        } else {
                            Some("waiting".to_string())
                        }
                    }
                    _ => ag.status.clone(),
                }
            };
            let mut meta_obj = ag
                .meta
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            meta_obj.insert("last_hook_event".to_string(), json!(canonical_event));
            meta_obj.insert("last_hook_at".to_string(), json!(&ts));
            if let Some(ref t) = tool_name {
                meta_obj.insert("last_tool".to_string(), json!(t));
            }
            if let Some(ref c) = cli_source {
                meta_obj.insert("cli".to_string(), json!(c));
            }
            if let Some(ref sid) = session_id {
                meta_obj.insert("session_id".to_string(), json!(sid));
            }
            let meta_json = serde_json::to_string(&Value::Object(meta_obj))?;
            sqlx::query(
                "UPDATE runtime_agents SET status = ?, meta_json = ?, seen_at = ?, updated_at = ? WHERE uri = ?",
            )
            .bind(&next_agent_status)
            .bind(&meta_json)
            .bind(&ts)
            .bind(&ts)
            .bind(&ag.uri)
            .execute(&mut *tx)
            .await?;
            agent_updated = true;
        }

        // 2. Resolve target TODO
        let mut target_todo_row: Option<(i64, String, Todo)> = None;
        if let (Some(iid), Some(tn)) = (explicit_issue_id, explicit_todo_id) {
            let row = sqlx::query(
                "SELECT t.*, i.status AS issue_status
                 FROM todos t
                 JOIN issues i ON i.id = t.issue_id
                 WHERE t.issue_id = ? AND t.n = ?",
            )
            .bind(iid)
            .bind(tn)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                HubError::not_found("todo_not_found", format!("Todo #{iid}/{tn} not found"))
            })?;
            let issue_status: String = row.get("issue_status");
            target_todo_row = Some((iid, issue_status, Self::row_to_todo(&row)));
        } else {
            let mut candidates: Vec<String> = Vec::new();
            for c in [
                effective_uri.as_deref(),
                resolved_uri.as_deref(),
                raw_agent_addr.as_deref(),
                matched_agent.as_ref().and_then(|a| a.address.as_deref()),
            ]
            .into_iter()
            .flatten()
            {
                let trimmed = c.trim();
                if !trimmed.is_empty() && !candidates.iter().any(|x| x == trimmed) {
                    candidates.push(trimmed.to_string());
                }
            }
            if let Some(iid) = explicit_issue_id {
                let rows = sqlx::query(
                    "SELECT t.*, i.status AS issue_status
                     FROM todos t
                     JOIN issues i ON i.id = t.issue_id
                     WHERE t.issue_id = ? AND t.state IN ('doing', 'ask')
                     ORDER BY CASE WHEN t.state = 'doing' THEN 0 ELSE 1 END, t.updated_at DESC, t.n DESC",
                )
                .bind(iid)
                .fetch_all(&mut *tx)
                .await?;
                let picked = rows
                    .iter()
                    .find(|r| {
                        let ag: Option<String> = r.get("agent");
                        !candidates.is_empty()
                            && ag
                                .as_deref()
                                .is_some_and(|a| candidates.iter().any(|c| c == a.trim()))
                    })
                    .or_else(|| rows.first());
                if let Some(r) = picked {
                    let issue_status: String = r.get("issue_status");
                    target_todo_row = Some((iid, issue_status, Self::row_to_todo(r)));
                }
            } else if !candidates.is_empty() {
                let rows = sqlx::query(
                    "SELECT t.*, i.status AS issue_status
                     FROM todos t
                     JOIN issues i ON i.id = t.issue_id
                     WHERE i.status = 'open' AND t.state IN ('doing', 'ask')
                     ORDER BY CASE WHEN t.state = 'doing' THEN 0 ELSE 1 END, t.updated_at DESC, t.issue_id DESC, t.n DESC",
                )
                .fetch_all(&mut *tx)
                .await?;
                for r in &rows {
                    let ag: Option<String> = r.get("agent");
                    if let Some(a) = ag.as_deref().map(str::trim)
                        && candidates.iter().any(|c| c == a)
                    {
                        let iid: i64 = r.get("issue_id");
                        let issue_status: String = r.get("issue_status");
                        target_todo_row = Some((iid, issue_status, Self::row_to_todo(r)));
                        break;
                    }
                }
            }
        }

        // 3. Merge redacted telemetry into target TODO (hook > push > passive)
        let mut updated_todo: Option<TodoWithIssue> = None;
        let mut todo_updated = false;
        let mut matched_issue_id: Option<i64> = None;
        let mut matched_todo_id: Option<i64> = None;
        let mut resulting_liveness: Option<TodoLiveness> = None;

        if let Some((iid, issue_status, existing)) = target_todo_row {
            matched_issue_id = Some(iid);
            matched_todo_id = Some(existing.n);

            if matches!(existing.state.as_str(), "done" | "dropped") {
                resulting_liveness = existing.liveness.or(Some(TodoLiveness::Completed));
                updated_todo = Some(TodoWithIssue {
                    issue: iid,
                    status: issue_status,
                    todo: existing,
                });
            } else {
                let mut ev = existing.evidence.clone().unwrap_or_default();
                ev.extra
                    .insert("telemetry_source".to_string(), json!("hook"));
                ev.extra
                    .insert("last_hook_event".to_string(), json!(canonical_event));
                ev.extra.insert("last_hook_at".to_string(), json!(&ts));
                if let Some(ref c) = cli_source {
                    ev.extra.insert("cli".to_string(), json!(c));
                }
                if let Some(ref sid) = session_id {
                    ev.extra.insert("session_id".to_string(), json!(sid));
                }
                if let Some(ref t) = tool_name {
                    ev.extra.insert("last_tool".to_string(), json!(t));
                }
                if let Some(ref s) = action_text {
                    ev.extra.insert("last_hook_summary".to_string(), json!(s));
                }

                let existing_note_source = ev
                    .extra
                    .get("note_source")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let preserve_push_note = existing.progress_note.is_some()
                    && existing_note_source.as_deref().unwrap_or("push") == "push";

                let (next_liveness, next_heartbeat, next_progress_note) = if is_subagent {
                    // Subagent hook events never clobber parent liveness or progress_note
                    let hb = match canonical_event {
                        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "UserPromptSubmit"
                        | "SessionStart" => Some(ts.clone()),
                        _ => existing.last_heartbeat.clone(),
                    };
                    (existing.liveness, hb, existing.progress_note.clone())
                } else {
                    match canonical_event {
                        "PreToolUse" | "PostToolUse" | "UserPromptSubmit" | "SessionStart" => {
                            ev.extra.remove("error");
                            ev.extra.remove("error_reason");
                            let note = if preserve_push_note {
                                existing.progress_note.clone()
                            } else if let Some(ref s) = action_text {
                                ev.extra.insert("note_source".to_string(), json!("hook"));
                                Some(s.clone())
                            } else {
                                existing.progress_note.clone()
                            };
                            (Some(TodoLiveness::Active), Some(ts.clone()), note)
                        }
                        "PostToolUseFailure" => {
                            if let Some(ref s) = redacted_error.as_ref().or(action_text.as_ref()) {
                                ev.extra.insert("last_tool_error".to_string(), json!(s));
                            }
                            let note = if preserve_push_note {
                                existing.progress_note.clone()
                            } else if let Some(ref s) = action_text {
                                ev.extra.insert("note_source".to_string(), json!("hook"));
                                Some(s.clone())
                            } else {
                                existing.progress_note.clone()
                            };
                            (Some(TodoLiveness::Active), Some(ts.clone()), note)
                        }
                        "StopFailure" => {
                            let reason = redacted_error
                                .clone()
                                .or_else(|| action_text.clone())
                                .unwrap_or_else(|| "StopFailure".to_string());
                            ev.extra.insert("error".to_string(), json!(true));
                            ev.extra.insert("error_reason".to_string(), json!(&reason));
                            ev.extra.insert("note_source".to_string(), json!("hook"));
                            let note = action_text
                                .clone()
                                .unwrap_or_else(|| format!("Error: {reason}"));
                            let hb = existing.last_heartbeat.clone().or_else(|| Some(ts.clone()));
                            (Some(TodoLiveness::Errored), hb, Some(note))
                        }
                        "Notification" => {
                            let liv = if summary.notification_is_idle {
                                existing.liveness
                            } else {
                                Some(TodoLiveness::WaitingHuman)
                            };
                            let note = if preserve_push_note || summary.notification_is_idle {
                                existing.progress_note.clone()
                            } else if let Some(ref s) = action_text {
                                ev.extra.insert("note_source".to_string(), json!("hook"));
                                Some(s.clone())
                            } else {
                                existing.progress_note.clone()
                            };
                            (liv, Some(ts.clone()), note)
                        }
                        "Stop" | "StopCancelled" | "SessionEnd" => {
                            let declares_wait = canonical_event != "SessionEnd"
                                && (todo_has_waiting_evidence(&existing)
                                    || todo_phase_is_waiting(&existing));
                            let liv = if declares_wait
                                || matches!(
                                    existing.liveness,
                                    Some(TodoLiveness::Errored | TodoLiveness::WaitingHuman)
                                )
                            {
                                existing.liveness
                            } else if existing.state == "doing" {
                                Some(TodoLiveness::UnreportedIdle)
                            } else {
                                existing.liveness
                            };
                            (liv, existing.last_heartbeat.clone(), existing.progress_note.clone())
                        }
                        _ => (
                            existing.liveness,
                            existing.last_heartbeat.clone(),
                            existing.progress_note.clone(),
                        ),
                    }
                };

                resulting_liveness = next_liveness;
                let evidence_json = serde_json::to_string(&ev)?;
                sqlx::query(
                    "UPDATE todos SET
                       progress_note = ?, evidence_json = ?, last_heartbeat = ?, liveness = ?, updated_at = ?
                     WHERE issue_id = ? AND n = ?",
                )
                .bind(&next_progress_note)
                .bind(&evidence_json)
                .bind(&next_heartbeat)
                .bind(next_liveness.map(|l| l.as_str().to_string()))
                .bind(&ts)
                .bind(iid)
                .bind(existing.n)
                .execute(&mut *tx)
                .await?;

                sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
                    .bind(&ts)
                    .bind(iid)
                    .execute(&mut *tx)
                    .await?;

                let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
                    .bind(iid)
                    .bind(existing.n)
                    .fetch_one(&mut *tx)
                    .await?;
                updated_todo = Some(TodoWithIssue {
                    issue: iid,
                    status: issue_status,
                    todo: Self::row_to_todo(&row),
                });
                todo_updated = true;
            }
        }

        // 4. Persist redacted hook.ingest event & broadcast SSE
        let entity_type = if matched_issue_id.is_some() {
            Some("todo")
        } else if effective_uri.is_some() {
            Some("agent")
        } else {
            Some("hook")
        };
        let entity_id = match (matched_issue_id, matched_todo_id) {
            (Some(iid), Some(tn)) => Some(format!("{iid}/{tn}")),
            _ => effective_uri.clone().or_else(|| session_id.clone()),
        };
        let actor = effective_uri.as_deref().or(raw_agent_addr.as_deref());
        let event_payload = json!({
            "event": canonical_event,
            "source": cli_source,
            "agent_uri": effective_uri,
            "session_id": session_id,
            "tool": tool_name,
            "action": summary.action,
            "error": redacted_error,
            "subagent_type": subagent_type,
            "todo_updated": todo_updated,
            "agent_updated": agent_updated,
            "issue_id": matched_issue_id,
            "todo_id": matched_todo_id,
            "liveness": resulting_liveness.map(|l| l.as_str()),
            "telemetry_source": "hook",
        });

        let ev = Self::log_event_tx(
            &mut tx,
            "hook.ingest",
            entity_type,
            entity_id.as_deref(),
            actor,
            Some(event_payload),
        )
        .await?;
        let event_id = ev.id;
        tx.commit().await?;
        self.publish_event(ev);

        Ok(HookIngestResponse {
            ok: true,
            event_id,
            event: canonical_event.to_string(),
            source: cli_source,
            agent_uri: effective_uri,
            tool: tool_name,
            action: summary.action,
            error: redacted_error,
            liveness: resulting_liveness,
            todo_updated,
            agent_updated,
            todo: updated_todo,
            created_at: ts,
        })
    }

    pub async fn delete_todo(&self, raw_issue: &str, raw_todo: &str) -> Result<Value, HubError> {
        let issue_id = parse_i64_id(raw_issue, '#', "invalid_issue_id")?;
        let todo_n = parse_i64_id(raw_todo, '#', "invalid_todo_id")?;
        let mut tx = self.begin_write().await?;
        let res = sqlx::query("DELETE FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() == 0 {
            return Err(HubError::not_found("todo_not_found", format!("Todo #{issue_id}/{todo_n} not found")));
        }
        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(now_iso())
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;
        Self::settle_issue_tx(&mut tx, issue_id).await?;
        let ev = Self::log_event_tx(&mut tx, "todo.delete", Some("todo"), Some(&format!("{issue_id}/{todo_n}")), None, None).await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(json!({ "deleted": true, "issue": issue_id, "n": todo_n }))
    }

    // ---------- Questions ----------

    fn row_to_question(r: &SqliteRow) -> Question {
        Question {
            id: r.get("id"),
            status: r.get("status"),
            ref_id: r.get("ref"),
            from: r.get("from_agent"),
            text: r.get("text"),
            opts: parse_opt_json(r.get("opts_json")),
            rec: r.get("rec"),
            parts: parse_opt_json(r.get("parts_json")),
            issue: r.get("issue_id"),
            todo: r.get("todo_n"),
            doc: r.get("doc"),
            docs: parse_opt_json(r.get("docs_json")),
            draft_files: parse_opt_json(r.get("draft_files_json")),
            answer: parse_opt_json(r.get("answer_json")),
            created: r.get("created_at"),
            answered: r.get("answered_at"),
            extra: parse_extra_map(r.get("extra_json")),
        }
    }

    async fn list_questions_tx(
        tx: &mut Transaction<'_, Sqlite>,
        status: Option<&str>,
    ) -> Result<QuestionsList, HubError> {
        let rows = match status {
            Some(s) => sqlx::query("SELECT * FROM questions WHERE status = ? ORDER BY id ASC")
                .bind(s)
                .fetch_all(&mut **tx)
                .await?,
            None => sqlx::query("SELECT * FROM questions ORDER BY id ASC")
                .fetch_all(&mut **tx)
                .await?,
        };
        let next = Self::next_id_tx(tx, "questions", "questions_next").await?;
        Ok(QuestionsList {
            next,
            items: rows.iter().map(Self::row_to_question).collect(),
        })
    }

    pub async fn list_questions(&self, status: Option<&str>) -> Result<QuestionsList, HubError> {
        let mut tx = self.pool.begin().await?;
        let list = Self::list_questions_tx(&mut tx, status).await?;
        tx.commit().await?;
        Ok(list)
    }

    pub async fn get_question(&self, raw_id: &str) -> Result<Option<Question>, HubError> {
        let id = parse_i64_id(raw_id, 'Q', "invalid_question_id")?;
        Ok(sqlx::query("SELECT * FROM questions WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(Self::row_to_question))
    }

    pub async fn create_question(&self, input: Value) -> Result<Question, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let has_text = val_str(obj, "text").is_some_and(|s| !s.trim().is_empty());
        let has_parts = obj.get("parts").is_some_and(Value::is_array);
        if !has_text && !has_parts {
            return Err(HubError::bad_request("missing_text", "Question text or parts is required"));
        }
        let mut tx = self.begin_write().await?;
        let id = match obj.get("id") {
            Some(Value::Number(n)) => n.as_i64().filter(|&v| v > 0)
                .ok_or_else(|| HubError::bad_request("invalid_question_id", "Question id must be positive"))?,
            Some(Value::String(s)) => parse_i64_id(s, 'Q', "invalid_question_id")?,
            _ => Self::next_id_tx(&mut tx, "questions", "questions_next").await?,
        };
        let ts = now_iso();
        Self::upsert_question_row_tx(&mut tx, id, obj, Some(&ts)).await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "question.upsert",
            Some("question"),
            Some(&id.to_string()),
            val_str(obj, "from").as_deref(),
            Some(json!({ "status": val_str(obj, "status").unwrap_or_else(|| "open".into()) })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        self.get_question(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))
    }

    pub async fn answer_question(&self, raw_id: &str, input: Value) -> Result<Question, HubError> {
        let id = parse_i64_id(raw_id, 'Q', "invalid_question_id")?;
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let force = obj.get("force").and_then(Value::as_bool).unwrap_or(false);
        let mut tx = self.begin_write().await?;
        let row = sqlx::query(
            "SELECT status, from_agent, issue_id, todo_n, doc FROM questions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))?;
        let status: String = row.get("status");
        let from_agent: Option<String> = row.get("from_agent");
        let issue_id: Option<i64> = row.get("issue_id");
        let todo_n: Option<i64> = row.get("todo_n");
        let q_doc: Option<String> = row.get("doc");
        if status != "open" && !force {
            return Err(HubError::conflict("already_answered", format!("Question Q{id} is already answered")));
        }
        let answer = obj.get("answer").filter(|v| v.is_object()).cloned().unwrap_or_else(|| {
            let mut copy = obj.clone();
            copy.remove("force");
            Value::Object(copy)
        });
        sqlx::query("UPDATE questions SET status = 'answered', answer_json = ?, answered_at = ? WHERE id = ?")
            .bind(answer.to_string())
            .bind(val_str(obj, "answered").unwrap_or_else(now_iso))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let answer_text = answer
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                answer
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let answer_by = answer.get("by").and_then(Value::as_str).map(str::to_string);
        let to_agent = answer
            .get("to")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| from_agent.clone());
        let ev = Self::log_event_tx(
            &mut tx,
            "question.answered",
            Some("question"),
            Some(&id.to_string()),
            answer_by.as_deref(),
            Some(json!({
                "id": id,
                "choice": answer.get("choice"),
                "label": answer.get("label"),
                "text": answer_text,
                "from": from_agent,
                "to": to_agent,
                "by": answer_by,
                "issue": issue_id,
                "todo": todo_n,
                "doc": q_doc,
            })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        self.get_question(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))
    }

    // ---------- Docs & Doc Answers ----------

    const DOC_META_COLS: &'static str = "path, doc_id, kind, title, state, version, open_json, author, owner, project, checked_json, created_at, updated_at, last_answer_json, extra_json";

    fn row_to_doc(r: &SqliteRow) -> Doc {
        Doc {
            path: r.get("path"),
            id: r.get("doc_id"),
            kind: r.get("kind"),
            title: r.get("title"),
            state: r.get("state"),
            version: r.get("version"),
            open: parse_opt_json(r.get("open_json")),
            author: r.get("author"),
            owner: r.get("owner"),
            project: r.get("project"),
            checked: parse_opt_json(r.get("checked_json")),
            created: r.get("created_at"),
            updated: r.get("updated_at"),
            last_answer: parse_opt_json(r.get("last_answer_json")),
            extra: parse_extra_map(r.get("extra_json")),
        }
    }

    fn row_to_doc_answer(r: &SqliteRow) -> DocAnswer {
        DocAnswer {
            id: r.get("id"),
            doc_path: r.get("doc_path"),
            doc_id: r.get("doc_id"),
            to: r.get("to_agent"),
            text: r.get("text"),
            by: r.get("by_agent"),
            at: r.get("answered_at"),
        }
    }

    async fn find_doc_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id_or_path: &str,
    ) -> Result<Option<SqliteRow>, HubError> {
        let key = normalize_doc_path(id_or_path);
        let by_path = format!("SELECT {} FROM docs WHERE path = ?", Self::DOC_META_COLS);
        if let Some(r) = sqlx::query(&by_path)
            .bind(&key)
            .fetch_optional(&mut **tx)
            .await?
        {
            return Ok(Some(r));
        }
        let by_id = format!(
            "SELECT {} FROM docs WHERE LOWER(doc_id) = LOWER(?) ORDER BY updated_at DESC LIMIT 1",
            Self::DOC_META_COLS
        );
        Ok(sqlx::query(&by_id)
            .bind(id_or_path.trim())
            .fetch_optional(&mut **tx)
            .await?)
    }

    pub async fn get_doc_html(&self, id_or_path: &str) -> Result<Option<(Doc, Option<String>)>, HubError> {
        let mut tx = self.pool.begin().await?;
        let key = normalize_doc_path(id_or_path);
        let row = if let Some(r) = sqlx::query("SELECT * FROM docs WHERE path = ?")
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?
        {
            r
        } else {
            let Some(r) = sqlx::query(
                "SELECT * FROM docs WHERE LOWER(doc_id) = LOWER(?) ORDER BY updated_at DESC LIMIT 1",
            )
            .bind(id_or_path.trim())
            .fetch_optional(&mut *tx)
            .await?
            else {
                return Ok(None);
            };
            r
        };
        let html: Option<String> = row.get("html_content");
        let doc = Self::row_to_doc(&row);
        tx.commit().await?;
        Ok(Some((doc, html)))
    }

    pub async fn upsert_doc_content(&self, input: Value) -> Result<Doc, HubError> {
        let obj = input
            .as_object()
            .ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let html = val_str(obj, "html_content")
            .or_else(|| val_str(obj, "htmlContent"))
            .ok_or_else(|| HubError::bad_request("missing_html_content", "html_content is required"))?;
        let raw_key = val_str(obj, "path")
            .or_else(|| val_str(obj, "id"))
            .or_else(|| val_str(obj, "doc_id"))
            .ok_or_else(|| HubError::bad_request("missing_path", "Doc path or id is required"))?;
        let mut tx = self.begin_write().await?;
        let ts = now_iso();
        let doc_path = if let Some(existing) = Self::find_doc_row_tx(&mut tx, &raw_key).await? {
            let p: String = existing.get("path");
            let mut merged = serde_json::to_value(Self::row_to_doc(&existing))?
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (k, v) in obj {
                merged.insert(k.clone(), v.clone());
            }
            merged.insert("path".into(), Value::String(p.clone()));
            merged.insert("html_content".into(), Value::String(html));
            merged.insert("updated".into(), Value::String(ts.clone()));
            Self::upsert_doc_row_tx(&mut tx, &p, &merged, Some(&ts)).await?;
            p
        } else {
            let p = normalize_doc_path(&raw_key);
            if p.trim().is_empty() {
                return Err(HubError::bad_request("missing_path", "Doc path cannot be empty"));
            }
            let mut merged = obj.clone();
            merged.insert("path".into(), Value::String(p.clone()));
            merged.insert("html_content".into(), Value::String(html));
            merged.insert("updated".into(), Value::String(ts.clone()));
            Self::upsert_doc_row_tx(&mut tx, &p, &merged, Some(&ts)).await?;
            p
        };
        let by_path = format!("SELECT {} FROM docs WHERE path = ?", Self::DOC_META_COLS);
        let row = sqlx::query(&by_path)
            .bind(&doc_path)
            .fetch_one(&mut *tx)
            .await?;
        let doc = Self::row_to_doc(&row);
        let ev = Self::log_event_tx(
            &mut tx,
            "doc.upsert",
            Some("doc"),
            doc.id.as_deref().or(Some(&doc_path)),
            doc.owner.as_deref().or(doc.author.as_deref()),
            Some(json!({ "path": doc_path, "has_html": true })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(doc)
    }

    async fn list_docs_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<DocsList, HubError> {
        let q = format!("SELECT {} FROM docs ORDER BY created_at ASC, path ASC", Self::DOC_META_COLS);
        let rows = sqlx::query(&q)
            .fetch_all(&mut **tx)
            .await?;
        Ok(DocsList { items: rows.iter().map(Self::row_to_doc).collect() })
    }

    pub async fn list_docs(&self) -> Result<DocsList, HubError> {
        let mut tx = self.pool.begin().await?;
        let list = Self::list_docs_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(list)
    }

    pub async fn get_doc(&self, id_or_path: &str) -> Result<Option<DocDetail>, HubError> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = Self::find_doc_row_tx(&mut tx, id_or_path).await? else { return Ok(None); };
        let doc = Self::row_to_doc(&row);
        let answers = sqlx::query("SELECT * FROM doc_answers WHERE doc_path = ? ORDER BY id ASC")
            .bind(&doc.path)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(Self::row_to_doc_answer)
            .collect();
        tx.commit().await?;
        Ok(Some(DocDetail { doc, answers }))
    }

    pub async fn list_doc_answers(&self, id_or_path: &str) -> Result<Vec<DocAnswer>, HubError> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = Self::find_doc_row_tx(&mut tx, id_or_path).await? else { return Ok(Vec::new()); };
        let path: String = row.get("path");
        let answers = sqlx::query("SELECT * FROM doc_answers WHERE doc_path = ? ORDER BY id ASC")
            .bind(&path)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(Self::row_to_doc_answer)
            .collect();
        tx.commit().await?;
        Ok(answers)
    }

    async fn insert_doc_answer_tx(
        tx: &mut Transaction<'_, Sqlite>,
        doc_path: &str,
        doc_id: Option<&str>,
        answer: &Map<String, Value>,
        fallback_ts: Option<&str>,
    ) -> Result<(DocAnswer, bool), HubError> {
        let answered_at = val_str(answer, "at").unwrap_or_else(|| fallback_ts.unwrap_or("").to_string());
        let to_agent = val_str(answer, "to");
        let text = val_str(answer, "text").unwrap_or_default();
        let dedup_key = sha256_json(&json!([doc_path, answered_at, to_agent, text]));
        let res = sqlx::query(
            "INSERT INTO doc_answers (doc_path, doc_id, to_agent, text, by_agent, answered_at, dedup_key)
             VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(dedup_key) DO NOTHING",
        )
        .bind(doc_path)
        .bind(doc_id)
        .bind(&to_agent)
        .bind(&text)
        .bind(val_str(answer, "by"))
        .bind(&answered_at)
        .bind(&dedup_key)
        .execute(&mut **tx)
        .await?;
        let row = sqlx::query("SELECT * FROM doc_answers WHERE dedup_key = ?")
            .bind(&dedup_key)
            .fetch_one(&mut **tx)
            .await?;
        Ok((Self::row_to_doc_answer(&row), res.rows_affected() > 0))
    }

    pub async fn upsert_doc(&self, input: Value) -> Result<Doc, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let raw_path = val_str(obj, "path")
            .or_else(|| val_str(obj, "id"))
            .ok_or_else(|| HubError::bad_request("missing_path", "Doc path or id is required"))?;
        let doc_path = normalize_doc_path(&raw_path);
        if doc_path.trim().is_empty() {
            return Err(HubError::bad_request("missing_path", "Doc path cannot be empty"));
        }
        let mut tx = self.begin_write().await?;
        let by_path = format!("SELECT {} FROM docs WHERE path = ?", Self::DOC_META_COLS);
        let mut merged = match sqlx::query(&by_path)
            .bind(&doc_path)
            .fetch_optional(&mut *tx)
            .await?
        {
            Some(r) => serde_json::to_value(Self::row_to_doc(&r))?.as_object().cloned().unwrap_or_default(),
            None => Map::new(),
        };
        for (k, v) in obj {
            merged.insert(k.clone(), v.clone());
        }
        let ts = now_iso();
        merged.insert("path".into(), Value::String(doc_path.clone()));
        if !obj.contains_key("updated") {
            merged.insert("updated".into(), Value::String(ts.clone()));
        }
        Self::upsert_doc_row_tx(&mut tx, &doc_path, &merged, Some(&ts)).await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "doc.upsert",
            Some("doc"),
            val_str(&merged, "id").as_deref().or(Some(&doc_path)),
            val_str(&merged, "owner").or_else(|| val_str(&merged, "author")).as_deref(),
            Some(json!({ "path": doc_path })),
        )
        .await?;
        let row = sqlx::query(&by_path)
            .bind(&doc_path)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(Self::row_to_doc(&row))
    }
}

const DOC_ANSWER_INTERNAL_TARGET: &str = "직접 답변 (전달 안 함)";
const DOC_ANSWER_DUP_WINDOW_SECS: i64 = 5;

#[derive(Debug, Clone)]
pub struct DocAnswerResult {
    pub answer: DocAnswer,
    pub resolved_questions: Vec<i64>,
    pub deduplicated: bool,
}

fn is_windows_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

fn canonical_wsl_path(raw: &str) -> String {
    let norm = normalize_doc_path(raw).trim().to_string();
    let lower = norm.to_ascii_lowercase();
    let rest = if lower.starts_with("//wsl.localhost/") {
        Some(&norm["//wsl.localhost/".len()..])
    } else if lower.starts_with("//wsl$/") {
        Some(&norm["//wsl$/".len()..])
    } else {
        None
    };
    if let Some(after_host) = rest
        && let Some(slash_idx) = after_host.find('/')
    {
        return after_host[slash_idx..].to_string();
    }
    norm
}

fn same_doc_path(a: &str, b: &str) -> bool {
    let na = normalize_doc_path(a).trim().to_string();
    let nb = normalize_doc_path(b).trim().to_string();
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    if is_windows_drive_path(&na) && is_windows_drive_path(&nb) && na.eq_ignore_ascii_case(&nb) {
        return true;
    }
    let ca = canonical_wsl_path(&na);
    let cb = canonical_wsl_path(&nb);
    !ca.is_empty() && ca == cb
}

fn question_doc_refs(q: &Question) -> Vec<String> {
    let mut refs = Vec::new();
    if let Some(ref d) = q.doc {
        let t = d.trim();
        if !t.is_empty() {
            refs.push(t.to_string());
        }
    }
    if let Some(arr) = q.docs.as_ref().and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    refs.push(t.to_string());
                }
            }
        }
    }
    refs
}

fn question_links_doc(q: &Question, doc_path: &str, doc_id: Option<&str>) -> bool {
    let clean_doc_id = doc_id.map(str::trim).filter(|s| !s.is_empty());
    for r in question_doc_refs(q) {
        if r.contains('/') || r.contains('\\') {
            if same_doc_path(&r, doc_path) {
                return true;
            }
        } else if let Some(id) = clean_doc_id
            && r.eq_ignore_ascii_case(id)
        {
            return true;
        }
    }
    false
}

fn extract_doc_id_from_text(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let start = lower.find("[o-mode ")?;
    let after = &text[start + "[o-mode ".len()..];
    let end = after.find(']')?;
    let candidate = after[..end].trim();
    if !candidate.is_empty()
        && candidate.contains('-')
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && candidate.bytes().any(|b| b.is_ascii_digit())
    {
        Some(candidate.to_ascii_uppercase())
    } else {
        None
    }
}

fn is_dn_key(raw: &str) -> Option<String> {
    let t = raw.trim();
    let mut bytes = t.bytes();
    let first = bytes.next()?;
    if first != b'D' && first != b'd' {
        return None;
    }
    let rest = &t[1..];
    if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
        Some(format!("D{rest}"))
    } else {
        None
    }
}

fn parse_decision_lines(text: &str) -> (Vec<(String, String)>, Option<String>) {
    let mut lines: Vec<(String, String)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("추가 지시") {
            let after_ws = rest.trim_start();
            if let Some(val) = after_ws.strip_prefix(':') {
                let v = val.trim();
                if !v.is_empty() {
                    notes.push(v.to_string());
                }
                continue;
            }
        }
        if let Some((lhs, rhs)) = trimmed.split_once(':')
            && let Some(key) = is_dn_key(lhs)
        {
            let val = rhs.trim();
            if !val.is_empty() {
                if let Some(existing) = lines.iter_mut().find(|(k, _)| k == &key) {
                    existing.1 = val.to_string();
                } else {
                    lines.push((key, val.to_string()));
                }
            }
        }
    }
    let note = (!notes.is_empty()).then(|| notes.join(" / "));
    (lines, note)
}

fn extract_opt_strings(opts: Option<&Value>) -> Vec<String> {
    opts.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.get("label").and_then(Value::as_str).map(str::to_string))
                        .or_else(|| v.get("text").and_then(Value::as_str).map(str::to_string))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_choice_value(opts: Option<&Value>, raw_val: &str) -> (Option<i64>, String, String) {
    let trimmed = raw_val.trim();
    let opt_labels = extract_opt_strings(opts);
    let digit_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len > 0 {
        let after = &trimmed[digit_len..];
        let boundary_ok = after.is_empty()
            || after.starts_with(char::is_whitespace)
            || after.starts_with('(')
            || after.starts_with('.')
            || after.starts_with(')')
            || after.starts_with('번');
        if boundary_ok
            && let Ok(n) = trimmed[..digit_len].parse::<i64>()
            && n >= 1
            && let Some(opt_lbl) = opt_labels.get((n - 1) as usize)
        {
            return (Some(n), opt_lbl.clone(), format!("{n} ({opt_lbl})"));
        }
    }
    let mut clean = trimmed;
    if let Some(rest) = clean.strip_prefix("기타") {
        let rest = rest.trim_start();
        if let Some(after_sep) = rest
            .strip_prefix('—')
            .or_else(|| rest.strip_prefix('-'))
            .or_else(|| rest.strip_prefix(':'))
        {
            clean = after_sep.trim();
        }
    }
    (None, clean.to_string(), format!("기타 — {clean}"))
}

fn extract_question_dn_binding(q: &Question) -> Option<(Option<String>, String)> {
    if let Some(ref r) = q.ref_id {
        let parts: Vec<&str> = r.split_whitespace().collect();
        if parts.len() == 2
            && let Some(dn) = is_dn_key(parts[1])
        {
            return Some((Some(parts[0].to_ascii_uppercase()), dn));
        }
        if parts.len() == 1
            && let Some(dn) = is_dn_key(parts[0])
        {
            return Some((None, dn));
        }
    }
    let trimmed = q.text.trim_start();
    if let Some(after_bracket) = trimmed.strip_prefix('[')
        && let Some(close_idx) = after_bracket.find(']')
    {
        let inner = after_bracket[..close_idx].trim();
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() == 2
            && let Some(dn) = is_dn_key(parts[1])
        {
            return Some((Some(parts[0].to_ascii_uppercase()), dn));
        }
        if parts.len() == 1
            && let Some(dn) = is_dn_key(parts[0])
        {
            return Some((None, dn));
        }
    }
    let first_tok = trimmed.split_whitespace().next()?;
    if let Some(dn) = is_dn_key(first_tok.trim_end_matches(':')) {
        return Some((None, dn));
    }
    None
}

fn extract_whole_summary(
    text: &str,
    decision_lines: &[(String, String)],
    note: Option<&str>,
) -> String {
    if !decision_lines.is_empty() {
        let mut bits: Vec<String> = decision_lines
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        if let Some(n) = note {
            bits.push(format!("추가 지시: {n}"));
        }
        return bits.join(" / ");
    }
    let raw_lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if raw_lines.len() > 1
        && raw_lines[0]
            .to_ascii_lowercase()
            .starts_with("[o-mode ")
    {
        return raw_lines[1..].join(" / ");
    }
    if !raw_lines.is_empty() {
        raw_lines.join(" / ")
    } else {
        text.trim().to_string()
    }
}

struct PlannedQuestionResolution {
    question: Question,
    answer: Value,
    choice: Option<i64>,
    label: String,
    text: String,
}

fn plan_doc_question_resolutions(
    open_questions: &[Question],
    doc_path: &str,
    doc_id: Option<&str>,
    text: &str,
    by_label: &str,
) -> Vec<PlannedQuestionResolution> {
    let effective_doc_id = doc_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .or_else(|| extract_doc_id_from_text(text));
    let (decision_lines, note) = parse_decision_lines(text);
    let whole_summary = extract_whole_summary(text, &decision_lines, note.as_deref());
    let mut planned = Vec::new();
    let mut handled_ids: HashSet<i64> = HashSet::new();

    // Pass 1: individual Dn ref questions (explicit ref or [DOC-ID Dn] / Dn prefix)
    if !decision_lines.is_empty() {
        for q in open_questions {
            let has_parts = q
                .parts
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if has_parts {
                continue;
            }
            let refs = question_doc_refs(q);
            let linked = question_links_doc(q, doc_path, effective_doc_id.as_deref());
            if !refs.is_empty() && !linked {
                continue;
            }
            let Some((bound_doc_id, dn_key)) = extract_question_dn_binding(q) else {
                continue;
            };
            if let Some(ref req_id) = bound_doc_id {
                let Some(ref eff_id) = effective_doc_id else {
                    continue;
                };
                if !req_id.eq_ignore_ascii_case(eff_id) {
                    continue;
                }
            } else if !linked {
                continue;
            }
            let Some((_, raw_val)) = decision_lines.iter().find(|(k, _)| k == &dn_key) else {
                continue;
            };
            let (choice, parsed_text, label) = parse_choice_value(q.opts.as_ref(), raw_val);
            let answer = json!({
                "choice": choice,
                "text": parsed_text,
                "label": label,
                "by": by_label,
                "to": DOC_ANSWER_INTERNAL_TARGET,
                "via": "doc_answer",
            });
            handled_ids.insert(q.id);
            planned.push(PlannedQuestionResolution {
                question: q.clone(),
                answer,
                choice,
                label,
                text: parsed_text,
            });
        }
    }

    // Pass 2: linked grouped (parts) questions and general --doc single questions
    for q in open_questions {
        if handled_ids.contains(&q.id) {
            continue;
        }
        if !question_links_doc(q, doc_path, effective_doc_id.as_deref()) {
            continue;
        }
        let parts_arr = q
            .parts
            .as_ref()
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());
        if let Some(parts) = parts_arr {
            let mut resolved_parts = Vec::with_capacity(parts.len());
            let mut label_lines = Vec::with_capacity(parts.len());
            let mut all_matched = true;
            for part in parts {
                let Some(raw_key) = part
                    .get("key")
                    .or_else(|| part.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    all_matched = false;
                    break;
                };
                let key_upper = raw_key.to_ascii_uppercase();
                let Some((_, raw_val)) = decision_lines.iter().find(|(k, _)| k == &key_upper)
                else {
                    all_matched = false;
                    break;
                };
                let (choice, parsed_text, p_label) = parse_choice_value(part.get("opts"), raw_val);
                let mut p_obj = Map::new();
                p_obj.insert("key".into(), json!(raw_key));
                if let Some(c) = choice {
                    p_obj.insert("choice".into(), json!(c));
                } else {
                    p_obj.insert("text".into(), json!(parsed_text));
                }
                p_obj.insert("label".into(), json!(p_label));
                label_lines.push(format!("{raw_key}: {p_label}"));
                resolved_parts.push(Value::Object(p_obj));
            }
            if !all_matched {
                continue;
            }
            if let Some(ref n) = note {
                label_lines.push(format!("추가 지시: {n}"));
            }
            let combined_label = label_lines.join("\n");
            let mut ans_obj = Map::new();
            ans_obj.insert("parts".into(), Value::Array(resolved_parts));
            ans_obj.insert("label".into(), json!(combined_label));
            if let Some(ref n) = note {
                ans_obj.insert("note".into(), json!(n));
            }
            ans_obj.insert("by".into(), json!(by_label));
            ans_obj.insert("to".into(), json!(DOC_ANSWER_INTERNAL_TARGET));
            ans_obj.insert("via".into(), json!("doc_answer"));
            handled_ids.insert(q.id);
            planned.push(PlannedQuestionResolution {
                question: q.clone(),
                answer: Value::Object(ans_obj),
                choice: None,
                label: combined_label.clone(),
                text: combined_label,
            });
        } else {
            // Do not close a Dn-specific question unless its Dn key is present in decision_lines
            if let Some((_, dn_key)) = extract_question_dn_binding(q)
                && !decision_lines.iter().any(|(k, _)| k == &dn_key)
            {
                continue;
            }
            let answer = json!({
                "choice": Value::Null,
                "text": whole_summary,
                "label": whole_summary,
                "by": by_label,
                "to": DOC_ANSWER_INTERNAL_TARGET,
                "via": "doc_answer",
            });
            handled_ids.insert(q.id);
            planned.push(PlannedQuestionResolution {
                question: q.clone(),
                answer,
                choice: None,
                label: whole_summary.clone(),
                text: whole_summary.clone(),
            });
        }
    }

    planned
}

fn is_recent_duplicate_doc_answer(
    prev_last_answer: Option<&Value>,
    incoming_text: &str,
    incoming_to: Option<&str>,
    now_utc: DateTime<Utc>,
) -> bool {
    let Some(prev) = prev_last_answer.and_then(Value::as_object) else {
        return false;
    };
    let prev_text = prev
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if prev_text != incoming_text.trim() {
        return false;
    }
    let prev_to = prev
        .get("to")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cur_to = incoming_to.map(str::trim).filter(|s| !s.is_empty());
    if prev_to != cur_to {
        return false;
    }
    let Some(prev_at_str) = prev.get("at").and_then(Value::as_str) else {
        return false;
    };
    let Ok(prev_at) = DateTime::parse_from_rfc3339(prev_at_str) else {
        return false;
    };
    let delta = now_utc.signed_duration_since(prev_at.with_timezone(&Utc)).num_seconds();
    (-1..=DOC_ANSWER_DUP_WINDOW_SECS).contains(&delta)
}

impl HubDb {
    async fn apply_doc_question_resolutions_tx(
        tx: &mut Transaction<'_, Sqlite>,
        plans: &[PlannedQuestionResolution],
        by_label: &str,
        ts: &str,
    ) -> Result<(Vec<i64>, Vec<StreamEvent>), HubError> {
        let mut resolved_ids = Vec::with_capacity(plans.len());
        let mut events = Vec::new();
        for plan in plans {
            let q = &plan.question;
            sqlx::query(
                "UPDATE questions SET status = 'answered', answer_json = ?, answered_at = ? WHERE id = ? AND status = 'open'",
            )
            .bind(plan.answer.to_string())
            .bind(ts)
            .bind(q.id)
            .execute(&mut **tx)
            .await?;
            resolved_ids.push(q.id);

            let q_ev = Self::log_event_tx(
                tx,
                "question.answered",
                Some("question"),
                Some(&q.id.to_string()),
                Some(by_label),
                Some(json!({
                    "id": q.id,
                    "choice": plan.choice,
                    "label": plan.label,
                    "text": plan.text,
                    "from": q.from,
                    "to": DOC_ANSWER_INTERNAL_TARGET,
                    "by": by_label,
                    "issue": q.issue,
                    "todo": q.todo,
                    "doc": q.doc,
                    "via": "doc_answer",
                    "skip_delivery": true,
                })),
            )
            .await?;
            events.push(q_ev);

            if let (Some(issue_id), Some(todo_n)) = (q.issue, q.todo) {
                let todo_res = sqlx::query(
                    "UPDATE todos SET state = 'doing', liveness = 'active', updated_at = ? WHERE issue_id = ? AND n = ? AND state = 'ask'",
                )
                .bind(ts)
                .bind(issue_id)
                .bind(todo_n)
                .execute(&mut **tx)
                .await?;
                if todo_res.rows_affected() > 0 {
                    let ag: Option<String> = sqlx::query_scalar(
                        "SELECT agent FROM todos WHERE issue_id = ? AND n = ?",
                    )
                    .bind(issue_id)
                    .bind(todo_n)
                    .fetch_optional(&mut **tx)
                    .await?
                    .flatten();
                    if ag.is_some() {
                        Self::demote_same_agent_doing_tx(tx, issue_id, todo_n, ag.as_deref(), ts)
                            .await?;
                    }
                    sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
                        .bind(ts)
                        .bind(issue_id)
                        .execute(&mut **tx)
                        .await?;
                    let todo_ev = Self::log_event_tx(
                        tx,
                        "todo.update",
                        Some("todo"),
                        Some(&format!("{issue_id}/{todo_n}")),
                        Some(by_label),
                        Some(json!({ "state": "doing", "via": "doc_answer", "question_id": q.id })),
                    )
                    .await?;
                    events.push(todo_ev);
                }
            }
        }
        Ok((resolved_ids, events))
    }

    pub async fn add_doc_answer(&self, id_or_path: &str, input: Value) -> Result<DocAnswerResult, HubError> {
        let obj = input
            .as_object()
            .ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let text = val_str(obj, "text").unwrap_or_default();
        if text.trim().is_empty() {
            return Err(HubError::bad_request("missing_text", "Answer text is required"));
        }
        let mut tx = self.begin_write().await?;
        let existing = Self::find_doc_row_tx(&mut tx, id_or_path)
            .await?
            .ok_or_else(|| HubError::not_found("doc_not_found", format!("Doc not found: {id_or_path}")))?;
        let doc_path: String = existing.get("path");
        let doc_id: Option<String> = existing.get("doc_id");
        let by = val_str(obj, "by");
        let by_label = by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("doc-viewer");

        let open_rows = sqlx::query("SELECT * FROM questions WHERE status = 'open' ORDER BY id ASC")
            .fetch_all(&mut *tx)
            .await?;
        let open_questions: Vec<Question> = open_rows.iter().map(Self::row_to_question).collect();
        let plans = plan_doc_question_resolutions(
            &open_questions,
            &doc_path,
            doc_id.as_deref(),
            &text,
            by_label,
        );

        let to = val_str(obj, "to")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                existing
                    .get::<Option<String>, _>("owner")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| plans.iter().find_map(|p| p.question.from.clone()));

        let ts = now_iso();
        let explicit_at = val_str(obj, "at")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if explicit_at.is_none() {
            let prev_last_answer = parse_opt_json(existing.get("last_answer_json"));
            if is_recent_duplicate_doc_answer(
                prev_last_answer.as_ref(),
                &text,
                to.as_deref(),
                Utc::now(),
            ) && let Some(prev_row) = sqlx::query(
                "SELECT * FROM doc_answers WHERE doc_path = ? ORDER BY id DESC LIMIT 1",
            )
            .bind(&doc_path)
            .fetch_optional(&mut *tx)
            .await?
            {
                let prev_ans = Self::row_to_doc_answer(&prev_row);
                let (resolved_questions, q_events) =
                    Self::apply_doc_question_resolutions_tx(&mut tx, &plans, by_label, &ts).await?;
                tx.commit().await?;
                for ev in q_events {
                    self.publish_event(ev);
                }
                return Ok(DocAnswerResult {
                    answer: prev_ans,
                    resolved_questions,
                    deduplicated: true,
                });
            }
        }

        let mut last_answer = Map::new();
        last_answer.insert("at".into(), Value::String(explicit_at.unwrap_or_else(|| ts.clone())));
        last_answer.insert("to".into(), to.clone().map(Value::String).unwrap_or(Value::Null));
        last_answer.insert("text".into(), Value::String(text));
        if let Some(ref b) = by {
            last_answer.insert("by".into(), Value::String(b.clone()));
        }

        let (inserted, was_new) =
            Self::insert_doc_answer_tx(&mut tx, &doc_path, doc_id.as_deref(), &last_answer, Some(&ts)).await?;
        sqlx::query("UPDATE docs SET last_answer_json = ?, updated_at = ? WHERE path = ?")
            .bind(Value::Object(last_answer).to_string())
            .bind(&ts)
            .bind(&doc_path)
            .execute(&mut *tx)
            .await?;

        let planned_ids: Vec<i64> = plans.iter().map(|p| p.question.id).collect();
        let doc_ev = if was_new {
            Some(
                Self::log_event_tx(
                    &mut tx,
                    "doc.answered",
                    Some("doc"),
                    doc_id.as_deref().or(Some(&doc_path)),
                    by.as_deref(),
                    Some(json!({
                        "doc_id": doc_id,
                        "path": doc_path,
                        "to": to,
                        "text": inserted.text,
                        "by": by,
                        "at": inserted.at,
                        "resolved_questions": planned_ids,
                    })),
                )
                .await?,
            )
        } else {
            None
        };

        let (resolved_questions, q_events) =
            Self::apply_doc_question_resolutions_tx(&mut tx, &plans, by_label, &ts).await?;

        tx.commit().await?;
        if let Some(ev) = doc_ev {
            self.publish_event(ev);
        }
        for ev in q_events {
            self.publish_event(ev);
        }
        Ok(DocAnswerResult {
            answer: inserted,
            resolved_questions,
            deduplicated: !was_new,
        })
    }

    // ---------- Baton Log ----------

    fn row_to_baton(r: &SqliteRow, include_id: bool) -> BatonEntry {
        BatonEntry {
            id: include_id.then(|| r.get("id")),
            at: r.get("at"),
            from: r.get("from_agent"),
            to: r.get("to_agent"),
            kind: r.get("kind"),
            model: r.get("model"),
            effort: r.get("effort"),
            reason: r.get("reason"),
            file: r.get("file"),
            steps: parse_opt_json(r.get("steps_json")),
            extra: parse_extra_map(r.get("extra_json")),
        }
    }

    pub async fn list_baton(&self) -> Result<Value, HubError> {
        let mut tx = self.pool.begin().await?;
        let mut cfg = Self::get_meta_tx(&mut tx, "baton_config")
            .await?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(default_baton_cfg);
        let rows = sqlx::query("SELECT * FROM baton_log ORDER BY id ASC")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        cfg.insert("log".into(), serde_json::to_value(rows.iter().map(|r| Self::row_to_baton(r, true)).collect::<Vec<_>>())?);
        Ok(Value::Object(cfg))
    }

    pub async fn add_baton_entry(&self, input: Value) -> Result<Value, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let mut tx = self.begin_write().await?;
        if obj.contains_key("on") || obj.contains_key("rules") || obj.contains_key("models") {
            let mut cfg = Self::get_meta_tx(&mut tx, "baton_config")
                .await?
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_else(default_baton_cfg);
            for k in ["on", "models", "rules"] {
                if let Some(v) = obj.get(k) {
                    cfg.insert(k.into(), v.clone());
                }
            }
            let cfg_val = Value::Object(cfg);
            Self::set_meta_tx(&mut tx, "baton_config", &cfg_val).await?;
            if !obj.contains_key("from") && !obj.contains_key("to") && !obj.contains_key("at") {
                let ev = Self::log_event_tx(&mut tx, "baton.config", Some("baton"), Some("config"), None, Some(json!({ "on": cfg_val.get("on") }))).await?;
                tx.commit().await?;
                self.publish_event(ev);
                return Ok(json!({ "config": cfg_val }));
            }
        }
        let ts = now_iso();
        let (row, _) = Self::upsert_baton_row_tx(&mut tx, obj, Some(&ts)).await?;
        let id: i64 = row.get("id");
        let ev = Self::log_event_tx(
            &mut tx,
            "baton.log",
            Some("baton"),
            Some(&id.to_string()),
            val_str(obj, "from").as_deref(),
            Some(json!({ "to": val_str(obj, "to"), "kind": val_str(obj, "kind") })),
        )
        .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(serde_json::to_value(Self::row_to_baton(&row, true))?)
    }

    pub async fn delete_baton_entry(&self, raw_id: &str) -> Result<Value, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_baton_id")?;
        let mut tx = self.begin_write().await?;
        if sqlx::query("DELETE FROM baton_log WHERE id = ?").bind(id).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("baton_not_found", format!("Baton log #{id} not found")));
        }
        let ev = Self::log_event_tx(&mut tx, "baton.delete", Some("baton"), Some(&id.to_string()), None, None).await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(json!({ "deleted": true, "id": id }))
    }

    // ---------- Inquiries Seen ----------

    fn row_to_inquiry(r: &SqliteRow, include_iid: bool) -> InquirySeen {
        InquirySeen {
            iid: include_iid.then(|| r.get("iid")),
            status: r.get("status"),
            reason: r.get("reason"),
            at: r.get("at"),
            o_issue: r.get("o_issue"),
            terminal: r.get("terminal"),
            title: r.get("title"),
            labels: parse_opt_json(r.get("labels_json")),
            url: r.get("url"),
            attachments: parse_opt_json(r.get("attachments_json")),
            extra: parse_extra_map(r.get("extra_json")),
        }
    }

    pub async fn list_inquiries(&self) -> Result<InquiriesList, HubError> {
        let mut tx = self.pool.begin().await?;
        let config = Self::get_meta_tx(&mut tx, "inquiry_config").await?.unwrap_or_else(|| json!({}));
        let rows = sqlx::query("SELECT * FROM inquiries_seen ORDER BY iid ASC")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut seen = BTreeMap::new();
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            seen.insert(r.get("iid"), Self::row_to_inquiry(r, false));
            items.push(Self::row_to_inquiry(r, true));
        }
        Ok(InquiriesList { config, seen, items })
    }

    pub async fn upsert_inquiry(&self, input: Value) -> Result<InquirySeen, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let iid = val_str(obj, "iid")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| HubError::bad_request("missing_iid", "Inquiry iid is required"))?;
        let ts = now_iso();
        let mut tx = self.begin_write().await?;
        Self::upsert_inquiry_row_tx(&mut tx, &iid, obj, Some(ts.clone()), &ts).await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "inquiry.upsert",
            Some("inquiry"),
            Some(&iid),
            val_str(obj, "terminal").as_deref(),
            Some(json!({ "status": val_str(obj, "status").unwrap_or_else(|| "seen".into()) })),
        )
        .await?;
        let row = sqlx::query("SELECT * FROM inquiries_seen WHERE iid = ?")
            .bind(&iid)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(Self::row_to_inquiry(&row, true))
    }

    pub async fn delete_inquiry(&self, iid: &str) -> Result<Value, HubError> {
        let key = iid.trim();
        let mut tx = self.begin_write().await?;
        if sqlx::query("DELETE FROM inquiries_seen WHERE iid = ?").bind(key).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("inquiry_not_found", format!("Inquiry {key} not found")));
        }
        let ev = Self::log_event_tx(&mut tx, "inquiry.delete", Some("inquiry"), Some(key), None, None).await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(json!({ "deleted": true, "iid": key }))
    }

    // ---------- Runtime Agents URI Registry ----------

    fn row_to_agent(r: &SqliteRow) -> RuntimeAgent {
        RuntimeAgent {
            uri: r.get("uri"),
            runtime: r.get("runtime"),
            address: r.get("address"),
            role: r.get("role"),
            program: r.get("program"),
            model: r.get("model"),
            effort: r.get("effort"),
            status: r.get("status"),
            parent_uri: r.get("parent_uri"),
            project: r.get("project"),
            meta: parse_opt_json(r.get("meta_json")),
            seen_at: r.get("seen_at"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        }
    }

    pub async fn list_agents(
        &self,
        runtime: Option<&str>,
        status: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<RuntimeAgent>, HubError> {
        let rt_filter = Self::normalize_runtime_filter(runtime)?;
        let status_filter = status
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let project_filter = project.map(str::trim).filter(|s| !s.is_empty());

        let rows = sqlx::query(
            "SELECT * FROM runtime_agents
             WHERE (?1 IS NULL OR runtime = ?1)
               AND (?2 IS NULL OR LOWER(status) = ?2)
               AND (?3 IS NULL OR project = ?3)
             ORDER BY uri ASC",
        )
        .bind(rt_filter)
        .bind(status_filter)
        .bind(project_filter)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(Self::row_to_agent).collect())
    }

    pub async fn upsert_agent(&self, input: UpsertAgentRequest) -> Result<RuntimeAgent, HubError> {
        let parsed = parse_runtime_uri(&input.uri)
            .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
        if let Some(ref rt) = input.runtime
            && rt.trim().to_ascii_lowercase() != parsed.runtime
        {
            return Err(HubError::bad_request(
                "runtime_mismatch",
                format!("URI scheme {}:// does not match runtime {rt}", parsed.runtime),
            ));
        }
        let canonical_parent = match input.parent_uri.as_deref() {
            Some(parent) => Some(
                parse_runtime_uri(parent)
                    .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?
                    .uri,
            ),
            None => None,
        };
        let address = input
            .address
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let ts = now_iso();
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query("SELECT * FROM runtime_agents WHERE uri = ?")
            .bind(&parsed.uri)
            .fetch_optional(&mut *tx)
            .await?
            .as_ref()
            .map(Self::row_to_agent);

        let address = address
            .or_else(|| existing.as_ref().and_then(|e| e.address.clone()))
            .or_else(|| Some(parsed.address.clone()));
        let role = input.role.or_else(|| existing.as_ref().and_then(|e| e.role.clone()));
        let program = input.program.or_else(|| existing.as_ref().and_then(|e| e.program.clone()));
        let model = input.model.or_else(|| existing.as_ref().and_then(|e| e.model.clone()));
        let effort = input.effort.or_else(|| existing.as_ref().and_then(|e| e.effort.clone()));
        let status = input
            .status
            .or_else(|| existing.as_ref().and_then(|e| e.status.clone()))
            .unwrap_or_else(|| "active".into());
        let parent_uri = canonical_parent
            .or_else(|| existing.as_ref().and_then(|e| e.parent_uri.clone()));
        let project = input.project.or_else(|| existing.as_ref().and_then(|e| e.project.clone()));
        let meta = input.meta.or_else(|| existing.as_ref().and_then(|e| e.meta.clone()));
        let seen_at = input.seen_at.unwrap_or_else(|| ts.clone());

        sqlx::query(
            "INSERT INTO runtime_agents (
               uri, runtime, address, role, program, model, effort, status,
               parent_uri, project, meta_json, seen_at, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(uri) DO UPDATE SET
               runtime = excluded.runtime, address = excluded.address, role = excluded.role,
               program = excluded.program, model = excluded.model, effort = excluded.effort,
               status = excluded.status, parent_uri = excluded.parent_uri, project = excluded.project,
               meta_json = excluded.meta_json, seen_at = excluded.seen_at, updated_at = excluded.updated_at",
        )
        .bind(&parsed.uri)
        .bind(&parsed.runtime)
        .bind(&address)
        .bind(&role)
        .bind(&program)
        .bind(&model)
        .bind(&effort)
        .bind(&status)
        .bind(&parent_uri)
        .bind(&project)
        .bind(meta.as_ref().map(ToString::to_string))
        .bind(&seen_at)
        .bind(&ts)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
        let ev = Self::log_event_tx(
            &mut tx,
            "agent.upsert",
            Some("agent"),
            Some(&parsed.uri),
            Some(&parsed.uri),
            Some(json!({ "runtime": parsed.runtime, "role": role, "status": status })),
        )
        .await?;
        let row = sqlx::query("SELECT * FROM runtime_agents WHERE uri = ?")
            .bind(&parsed.uri)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(Self::row_to_agent(&row))
    }

    pub async fn delete_agent(&self, uri: &str) -> Result<Value, HubError> {
        let key = parse_runtime_uri(uri)
            .map(|p| p.uri)
            .unwrap_or_else(|_| uri.trim().to_string());
        let mut tx = self.begin_write().await?;
        if sqlx::query("DELETE FROM runtime_agents WHERE uri = ?").bind(&key).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("agent_not_found", format!("Runtime agent not found: {key}")));
        }
        let ev = Self::log_event_tx(&mut tx, "agent.delete", Some("agent"), Some(&key), None, None).await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(json!({ "deleted": true, "uri": key }))
    }

    // ---------- Stage 3: Status, Cross-Runtime View, Agent Resolution & Handoff ----------

    pub async fn get_status(&self, auth_required: bool) -> Result<HubStatusResponse, HubError> {
        let (ok_val,): (i64,) = sqlx::query_as("SELECT 1").fetch_one(&self.pool).await?;
        let (journal,): (String,) = sqlx::query_as("PRAGMA journal_mode").fetch_one(&self.pool).await?;
        let (schema_version,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
        )
        .fetch_one(&self.pool)
        .await?;
        let counts = self.get_counts().await?;

        let open_row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM issues WHERE status = 'open') AS open_issues,
                (SELECT COUNT(*) FROM todos WHERE state != 'done') AS open_todos,
                (SELECT COUNT(*) FROM questions WHERE status = 'open') AS open_questions,
                (SELECT COUNT(*) FROM docs
                 WHERE COALESCE(LOWER(state), 'open') NOT IN (
                     'closed', 'approved', 'confirmed', 'superseded', 'done', '확정', '승인', '대체됨'
                 )
                 OR (open_json IS NOT NULL AND open_json NOT IN ('[]', 'null', ''))
                ) AS open_docs",
        )
        .fetch_one(&self.pool)
        .await?;
        let open = OpenCounts {
            issues: open_row.get("open_issues"),
            todos: open_row.get("open_todos"),
            questions: open_row.get("open_questions"),
            docs: open_row.get("open_docs"),
        };

        let mut runtimes: BTreeMap<String, RuntimeAgentStats> = SUPPORTED_RUNTIMES
            .iter()
            .map(|rt| ((*rt).to_string(), RuntimeAgentStats::default()))
            .collect();
        let rt_rows = sqlx::query(
            "SELECT runtime,
                    COUNT(*) AS total,
                    SUM(CASE
                        WHEN COALESCE(LOWER(status), 'active') IN ('active', 'running', 'busy', 'working')
                        THEN 1 ELSE 0
                    END) AS active
             FROM runtime_agents
             GROUP BY runtime",
        )
        .fetch_all(&self.pool)
        .await?;
        for r in rt_rows {
            let rt: String = r.get("runtime");
            let total: i64 = r.get("total");
            let active: i64 = r.get::<Option<i64>, _>("active").unwrap_or(0);
            runtimes.insert(rt, RuntimeAgentStats { total, active });
        }

        Ok(HubStatusResponse {
            ok: ok_val == 1,
            db: if ok_val == 1 { "ok".into() } else { "error".into() },
            journal_mode: journal.to_ascii_lowercase(),
            schema_version,
            auth_required,
            counts,
            open,
            runtimes,
            time: now_iso(),
        })
    }

    pub async fn resolve_agent(&self, raw_uri: &str) -> Result<AgentResolveResponse, HubError> {
        let parsed = parse_runtime_uri(raw_uri)
            .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
        let agent = sqlx::query("SELECT * FROM runtime_agents WHERE uri = ?")
            .bind(&parsed.uri)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(Self::row_to_agent);

        let legacy_alias: Option<&str> = if parsed.runtime == "herdr" {
            Some(parsed.address.as_str())
        } else {
            None
        };

        let todo_rows = sqlx::query(
            "SELECT t.*, i.title AS issue_title, i.status AS issue_status
             FROM todos t
             JOIN issues i ON i.id = t.issue_id
             WHERE t.agent = ?1 OR (?2 IS NOT NULL AND t.agent = ?2)
             ORDER BY t.issue_id ASC, t.n ASC",
        )
        .bind(&parsed.uri)
        .bind(legacy_alias)
        .fetch_all(&self.pool)
        .await?;
        let assigned_todos = todo_rows
            .iter()
            .map(|r| AgentTodoSummary {
                issue_id: r.get("issue_id"),
                issue_title: r.get("issue_title"),
                issue_status: r.get("issue_status"),
                todo: Self::row_to_todo(r),
            })
            .collect();

        let question_rows = sqlx::query(
            "SELECT * FROM questions
             WHERE status = 'open'
               AND (from_agent = ?1 OR (?2 IS NOT NULL AND from_agent = ?2))
             ORDER BY id ASC",
        )
        .bind(&parsed.uri)
        .bind(legacy_alias)
        .fetch_all(&self.pool)
        .await?;
        let open_questions = question_rows.iter().map(Self::row_to_question).collect();

        Ok(AgentResolveResponse {
            parsed,
            registered: agent.is_some(),
            agent,
            assigned_todos,
            open_questions,
        })
    }

    fn resolve_ref_uri(raw: &str, addr_to_uri: &HashMap<String, String>) -> Option<(String, String)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(parsed) = parse_runtime_uri(trimmed) {
            return Some((parsed.uri, parsed.runtime));
        }
        addr_to_uri
            .get(trimmed)
            .and_then(|uri| parse_runtime_uri(uri).ok())
            .map(|p| (p.uri, p.runtime))
    }

    fn event_matches_runtime(
        ev: &EventRecord,
        rt: &str,
        addr_to_uri: &HashMap<String, String>,
    ) -> bool {
        if ev
            .actor
            .as_deref()
            .and_then(|a| Self::resolve_ref_uri(a, addr_to_uri))
            .is_some_and(|(_, r)| r == rt)
        {
            return true;
        }
        if ev
            .entity_id
            .as_deref()
            .and_then(|id| Self::resolve_ref_uri(id, addr_to_uri))
            .is_some_and(|(_, r)| r == rt)
        {
            return true;
        }
        if let Some(obj) = ev.payload.as_ref().and_then(Value::as_object) {
            for key in ["runtime", "from_runtime", "to_runtime"] {
                if obj.get(key).and_then(Value::as_str) == Some(rt) {
                    return true;
                }
            }
            for key in ["from_uri", "to_uri", "agent"] {
                if obj
                    .get(key)
                    .and_then(Value::as_str)
                    .and_then(|s| Self::resolve_ref_uri(s, addr_to_uri))
                    .is_some_and(|(_, r)| r == rt)
                {
                    return true;
                }
            }
        }
        false
    }

    pub async fn get_cross_view(
        &self,
        runtime: Option<&str>,
        status: Option<&str>,
        project: Option<&str>,
        docs_limit: i64,
        events_limit: i64,
    ) -> Result<CrossViewResponse, HubError> {
        let rt_filter = Self::normalize_runtime_filter(runtime)?;
        let status_filter = status
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let project_filter = project.map(str::trim).filter(|s| !s.is_empty());
        let safe_docs_limit = docs_limit.clamp(1, 200);
        let safe_events_limit = events_limit.clamp(1, 200);

        let all_agents = self.list_agents(None, None, None).await?;
        let mut addr_to_uri: HashMap<String, String> = HashMap::new();
        for a in &all_agents {
            if let Some(ref addr) = a.address {
                addr_to_uri
                    .entry(addr.clone())
                    .and_modify(|existing| {
                        if a.runtime == "herdr" {
                            *existing = a.uri.clone();
                        }
                    })
                    .or_insert_with(|| a.uri.clone());
            }
        }

        let mut agents_by_runtime: BTreeMap<String, Vec<RuntimeAgent>> = match rt_filter.as_deref() {
            Some(rt) => {
                let mut m = BTreeMap::new();
                m.insert(rt.to_string(), Vec::new());
                m
            }
            None => SUPPORTED_RUNTIMES
                .iter()
                .map(|rt| ((*rt).to_string(), Vec::new()))
                .collect(),
        };
        for agent in all_agents {
            if let Some(ref rt) = rt_filter
                && &agent.runtime != rt
            {
                continue;
            }
            if let Some(ref st) = status_filter
                && !agent
                    .status
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(st))
            {
                continue;
            }
            if let Some(proj) = project_filter
                && agent.project.as_deref() != Some(proj)
            {
                continue;
            }
            agents_by_runtime
                .entry(agent.runtime.clone())
                .or_default()
                .push(agent);
        }

        let raw_open_issues = self.list_issues(Some("open")).await?.items;
        let mut open_issues = Vec::new();
        let mut matched_issue_ids = HashSet::new();
        for issue in raw_open_issues {
            let mut uris = BTreeSet::new();
            let mut runtimes = HashSet::new();
            if let Some(ref by) = issue.by
                && let Some((uri, rt)) = Self::resolve_ref_uri(by, &addr_to_uri)
            {
                uris.insert(uri);
                runtimes.insert(rt);
            }
            for td in &issue.todos {
                if let Some(ref ag) = td.agent
                    && let Some((uri, rt)) = Self::resolve_ref_uri(ag, &addr_to_uri)
                {
                    uris.insert(uri);
                    runtimes.insert(rt);
                }
            }
            if let Some(ref rt) = rt_filter
                && !runtimes.contains(rt)
            {
                continue;
            }
            matched_issue_ids.insert(issue.id);
            open_issues.push(CrossViewIssue {
                issue,
                agent_uris: uris.into_iter().collect(),
            });
        }

        let all_open_questions = self.list_questions(Some("open")).await?.items;
        let open_questions = match rt_filter.as_deref() {
            Some(rt) => all_open_questions
                .into_iter()
                .filter(|q| {
                    q.from
                        .as_deref()
                        .and_then(|f| Self::resolve_ref_uri(f, &addr_to_uri))
                        .is_some_and(|(_, r)| r == rt)
                        || q.issue.is_some_and(|iid| matched_issue_ids.contains(&iid))
                })
                .collect(),
            None => all_open_questions,
        };

        let doc_fetch_limit = if rt_filter.is_some() {
            (safe_docs_limit * 5).clamp(50, 1000)
        } else {
            safe_docs_limit
        };
        let doc_q = format!(
            "SELECT {} FROM docs ORDER BY updated_at DESC, path ASC LIMIT ?",
            Self::DOC_META_COLS
        );
        let doc_rows = sqlx::query(&doc_q)
            .bind(doc_fetch_limit)
            .fetch_all(&self.pool)
            .await?;
        let mut recent_docs: Vec<Doc> = doc_rows.iter().map(Self::row_to_doc).collect();
        if let Some(ref rt) = rt_filter {
            recent_docs.retain(|d| {
                d.owner
                    .as_deref()
                    .and_then(|o| Self::resolve_ref_uri(o, &addr_to_uri))
                    .is_some_and(|(_, r)| r == *rt)
                    || d.author
                        .as_deref()
                        .and_then(|a| Self::resolve_ref_uri(a, &addr_to_uri))
                        .is_some_and(|(_, r)| r == *rt)
            });
            recent_docs.truncate(safe_docs_limit as usize);
        }

        let event_fetch_limit = if rt_filter.is_some() {
            (safe_events_limit * 5).clamp(50, 1000)
        } else {
            safe_events_limit
        };
        let mut recent_events = self.list_events(event_fetch_limit, None).await?;
        if let Some(ref rt) = rt_filter {
            recent_events.retain(|ev| Self::event_matches_runtime(ev, rt, &addr_to_uri));
            recent_events.truncate(safe_events_limit as usize);
        }

        Ok(CrossViewResponse {
            runtime: rt_filter,
            agents_by_runtime,
            open_issues,
            open_questions,
            recent_docs,
            recent_events,
            time: now_iso(),
        })
    }

    pub async fn handoff(&self, input: HandoffRequest) -> Result<HandoffResponse, HubError> {
        let from = parse_runtime_uri(&input.from_uri)
            .map_err(|e| HubError::bad_request("invalid_runtime_uri", format!("Invalid from_uri: {e}")))?;
        let to = parse_runtime_uri(&input.to_uri)
            .map_err(|e| HubError::bad_request("invalid_runtime_uri", format!("Invalid to_uri: {e}")))?;
        if input.todo_id.is_some() && input.issue_id.is_none() {
            return Err(HubError::bad_request(
                "invalid_handoff_target",
                "issue_id is required when todo_id is specified",
            ));
        }
        if let Some(iid) = input.issue_id
            && iid <= 0
        {
            return Err(HubError::bad_request("invalid_issue_id", format!("Invalid issue_id: {iid}")));
        }
        if let Some(tid) = input.todo_id
            && tid <= 0
        {
            return Err(HubError::bad_request("invalid_todo_id", format!("Invalid todo_id: {tid}")));
        }

        let note = input
            .note
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cross_runtime = from.runtime != to.runtime;
        let ts = now_iso();

        let mut tx = self.begin_write().await?;
        if let Some(iid) = input.issue_id
            && sqlx::query_as::<_, (i64,)>("SELECT id FROM issues WHERE id = ?")
                .bind(iid)
                .fetch_optional(&mut *tx)
                .await?
                .is_none()
        {
            return Err(HubError::not_found("issue_not_found", format!("Issue #{iid} not found")));
        }

        let mut reassigned_todo: Option<TodoWithIssue> = None;
        if let (Some(iid), Some(tid)) = (input.issue_id, input.todo_id) {
            if sqlx::query_as::<_, (i64,)>("SELECT n FROM todos WHERE issue_id = ? AND n = ?")
                .bind(iid)
                .bind(tid)
                .fetch_optional(&mut *tx)
                .await?
                .is_none()
            {
                return Err(HubError::not_found("todo_not_found", format!("Todo #{iid}/{tid} not found")));
            }

            sqlx::query(
                "UPDATE todos SET agent = ?, from_agent = ?, updated_at = ? WHERE issue_id = ? AND n = ?",
            )
            .bind(&to.uri)
            .bind(&from.uri)
            .bind(&ts)
            .bind(iid)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
                .bind(&ts)
                .bind(iid)
                .execute(&mut *tx)
                .await?;

            let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
                .bind(iid)
                .bind(tid)
                .fetch_one(&mut *tx)
                .await?;
            let (status,): (String,) = sqlx::query_as("SELECT status FROM issues WHERE id = ?")
                .bind(iid)
                .fetch_one(&mut *tx)
                .await?;
            reassigned_todo = Some(TodoWithIssue {
                issue: iid,
                status,
                todo: Self::row_to_todo(&row),
            });
        }

        let (entity_type, entity_id) = match (input.issue_id, input.todo_id) {
            (Some(iid), Some(tid)) => ("todo", format!("{iid}/{tid}")),
            (Some(iid), None) => ("issue", iid.to_string()),
            _ => ("agent", to.uri.clone()),
        };

        let ev = Self::log_event_tx(
            &mut tx,
            "agent.handoff",
            Some(entity_type),
            Some(&entity_id),
            Some(&from.uri),
            Some(json!({
                "from_uri": from.uri,
                "from_runtime": from.runtime,
                "to_uri": to.uri,
                "to_runtime": to.runtime,
                "cross_runtime": cross_runtime,
                "issue_id": input.issue_id,
                "todo_id": input.todo_id,
                "note": note,
                "todo_reassigned": reassigned_todo.is_some(),
            })),
        )
        .await?;
        let event_id = ev.id;
        tx.commit().await?;
        self.publish_event(ev);

        Ok(HandoffResponse {
            ok: true,
            event_id,
            from,
            to,
            cross_runtime,
            issue_id: input.issue_id,
            todo_id: input.todo_id,
            note,
            todo_reassigned: reassigned_todo.is_some(),
            todo: reassigned_todo,
            created_at: ts,
        })
    }

    // ---------- Agent Work Tracking ----------

    fn find_runtime_agent<'a>(
        raw: &str,
        by_uri: &HashMap<String, &'a RuntimeAgent>,
        by_addr: &HashMap<String, &'a RuntimeAgent>,
    ) -> Option<&'a RuntimeAgent> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(parsed) = parse_runtime_uri(trimmed) {
            if let Some(a) = by_uri.get(&parsed.uri) {
                return Some(*a);
            }
            if parsed.runtime == "herdr"
                && let Some(a) = by_addr.get(&parsed.address)
            {
                return Some(*a);
            }
            return None;
        }
        by_addr
            .get(trimmed)
            .copied()
            .or_else(|| by_uri.get(&format!("herdr://{trimmed}")).copied())
    }

    pub async fn get_tracking(
        &self,
        status: Option<&str>,
        stale_sec: Option<i64>,
    ) -> Result<TrackingOverview, HubError> {
        let status_filter = match status.map(str::trim).filter(|s| !s.is_empty()) {
            None => "open".to_string(),
            Some(s) => {
                let lower = s.to_ascii_lowercase();
                if matches!(lower.as_str(), "open" | "all" | "closed") {
                    lower
                } else {
                    return Err(HubError::bad_request(
                        "invalid_status",
                        format!("Invalid tracking status filter: {s} (expected open, all, or closed)"),
                    ));
                }
            }
        };
        let threshold_sec = match stale_sec {
            None => 300,
            Some(v) if v > 0 => v,
            Some(v) => {
                return Err(HubError::bad_request(
                    "invalid_stale_sec",
                    format!("stale_sec must be positive, got {v}"),
                ));
            }
        };

        let mut tx = self.pool.begin().await?;
        let all_issues = Self::list_issues_tx(&mut tx, None).await?.items;
        let agent_rows = sqlx::query("SELECT * FROM runtime_agents ORDER BY uri ASC")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let all_agents: Vec<RuntimeAgent> = agent_rows.iter().map(Self::row_to_agent).collect();
        let mut by_uri: HashMap<String, &RuntimeAgent> = HashMap::new();
        let mut by_addr: HashMap<String, &RuntimeAgent> = HashMap::new();
        for a in &all_agents {
            by_uri.insert(a.uri.clone(), a);
            if let Some(ref addr) = a.address {
                by_addr
                    .entry(addr.clone())
                    .and_modify(|existing| {
                        if a.runtime == "herdr" {
                            *existing = a;
                        }
                    })
                    .or_insert(a);
            }
        }

        // Parents (by uri and address) that have at least one working or blocked child.
        let mut parents_with_active_children: HashSet<String> = HashSet::new();
        for a in &all_agents {
            if !(is_agent_active_status(a.status.as_deref())
                || is_agent_blocked_status(a.status.as_deref()))
            {
                continue;
            }
            let Some(parent) = a.parent_uri.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            let parsed = parse_runtime_uri(parent).ok();
            let found = Self::find_runtime_agent(parent, &by_uri, &by_addr);
            // A child that names itself as parent proves nothing.
            if parsed.as_ref().is_some_and(|p| p.uri == a.uri)
                || found.is_some_and(|p| p.uri == a.uri)
            {
                continue;
            }
            parents_with_active_children.insert(parent.to_string());
            if let Some(parsed) = parsed {
                // Bare addresses belong to herdr only (as in tracked_agents).
                if parsed.runtime == "herdr" {
                    parents_with_active_children.insert(parsed.address);
                }
                parents_with_active_children.insert(parsed.uri);
            }
            if let Some(p) = found {
                parents_with_active_children.insert(p.uri.clone());
                if p.runtime == "herdr"
                    && let Some(ref addr) = p.address
                {
                    parents_with_active_children.insert(addr.clone());
                }
            }
        }

        // Collect all agents with active doing/ask TODOs across all open issues
        let mut tracked_agents: HashSet<String> = HashSet::new();
        let mut open_issues_count: usize = 0;
        for issue in &all_issues {
            if issue.status == "open" {
                open_issues_count += 1;
                for td in &issue.todos {
                    if matches!(td.state.as_str(), "doing" | "ask")
                        && let Some(ref raw_ag) = td.agent
                    {
                        let trimmed = raw_ag.trim();
                        if !trimmed.is_empty() {
                            tracked_agents.insert(trimmed.to_string());
                            if let Ok(parsed) = parse_runtime_uri(trimmed) {
                                tracked_agents.insert(parsed.uri);
                                if parsed.runtime == "herdr" {
                                    tracked_agents.insert(parsed.address);
                                }
                            } else {
                                tracked_agents.insert(format!("herdr://{trimmed}"));
                            }
                            if let Some(matched) = Self::find_runtime_agent(trimmed, &by_uri, &by_addr) {
                                tracked_agents.insert(matched.uri.clone());
                                if let Some(ref addr) = matched.address {
                                    tracked_agents.insert(addr.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        let now = Utc::now();
        let mut issues_out: Vec<IssueTracking> = Vec::new();
        let mut errored_todos: Vec<TrackingAlert> = Vec::new();
        let mut stalled_todos: Vec<TrackingAlert> = Vec::new();
        let mut unreported_idle_todos: Vec<TrackingAlert> = Vec::new();
        let mut summary = TrackingSummary {
            open_issues: open_issues_count,
            ..Default::default()
        };

        for issue in all_issues {
            let include = match status_filter.as_str() {
                "all" => true,
                "open" => issue.status == "open",
                "closed" => issue.status == "closed",
                _ => false,
            };
            if !include {
                continue;
            }

            let mut working: Vec<Todo> = Vec::new();
            let mut remaining: Vec<Todo> = Vec::new();
            let mut done: Vec<Todo> = Vec::new();
            let mut ask_count: usize = 0;

            for mut td in issue.todos {
                match td.state.as_str() {
                    "doing" => {
                        let matched_agent = td
                            .agent
                            .as_deref()
                            .and_then(|a| Self::find_runtime_agent(a, &by_uri, &by_addr));
                        let ref_ts = td
                            .last_heartbeat
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| (!td.updated.trim().is_empty()).then_some(td.updated.as_str()));
                        let age_sec = ref_ts
                            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                            .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds().max(0));
                        let is_stale = age_sec.is_some_and(|age| age >= threshold_sec);
                        let has_agent = td.agent.as_deref().is_some_and(|s| !s.trim().is_empty());

                        let agent_has_active_child = matched_agent.is_some_and(|a| {
                            parents_with_active_children.contains(&a.uri)
                                || (a.runtime == "herdr"
                                    && a.address.as_deref().is_some_and(|addr| {
                                        parents_with_active_children.contains(addr)
                                    }))
                        }) || td
                            .agent
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|raw| parents_with_active_children.contains(raw));
                        // A live agent that waits on a child, a background job or a baton is healthy.
                        let is_legitimate_wait = matched_agent
                            .is_some_and(|a| !is_agent_exited_status(a.status.as_deref()))
                            && (todo_has_waiting_evidence(&td)
                                || agent_has_active_child
                                || todo_phase_is_waiting(&td));

                        if issue.status == "open" {
                            if td.liveness == Some(TodoLiveness::Errored)
                                || matched_agent
                                    .is_some_and(|a| is_agent_errored_status(a.status.as_deref()))
                                || todo_has_error_evidence(&td)
                            {
                                td.liveness = Some(TodoLiveness::Errored);
                                let reason = td
                                    .evidence
                                    .as_ref()
                                    .and_then(|ev| {
                                        ev.extra
                                            .get("error_reason")
                                            .or_else(|| ev.extra.get("error"))
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                    })
                                    .or_else(|| {
                                        matched_agent
                                            .filter(|a| is_agent_errored_status(a.status.as_deref()))
                                            .map(|a| {
                                                format!(
                                                    "Assigned agent {} has status '{}'",
                                                    a.uri,
                                                    a.status.as_deref().unwrap_or("errored")
                                                )
                                            })
                                    })
                                    .unwrap_or_else(|| "Todo marked errored".to_string());
                                errored_todos.push(TrackingAlert {
                                    kind: "errored".to_string(),
                                    issue_id: issue.id,
                                    issue_title: issue.title.clone(),
                                    todo_n: td.n,
                                    todo_text: td.text.clone(),
                                    agent: td.agent.clone(),
                                    agent_status: matched_agent.and_then(|a| a.status.clone()),
                                    phase: td.phase.clone(),
                                    progress_note: td.progress_note.clone(),
                                    last_heartbeat: td.last_heartbeat.clone(),
                                    stale_sec: age_sec,
                                    liveness: TodoLiveness::Errored,
                                    reason,
                                });
                            } else if td.liveness == Some(TodoLiveness::WaitingHuman)
                                || matched_agent
                                    .is_some_and(|a| is_agent_blocked_status(a.status.as_deref()))
                            {
                                td.liveness = Some(TodoLiveness::WaitingHuman);
                            } else if !is_legitimate_wait
                                && (td.liveness == Some(TodoLiveness::UnreportedIdle)
                                    || (has_agent
                                        && matched_agent
                                            .is_none_or(|a| !is_agent_active_status(a.status.as_deref()))))
                            {
                                td.liveness = Some(TodoLiveness::UnreportedIdle);
                                let reason = match matched_agent {
                                    None if has_agent => {
                                        "Assigned agent is missing from runtime_agents".to_string()
                                    }
                                    Some(a) => format!(
                                        "Assigned agent {} has status '{}'",
                                        a.uri,
                                        a.status.as_deref().unwrap_or("unknown")
                                    ),
                                    None => "Todo marked unreported_idle".to_string(),
                                };
                                unreported_idle_todos.push(TrackingAlert {
                                    kind: "unreported_idle".to_string(),
                                    issue_id: issue.id,
                                    issue_title: issue.title.clone(),
                                    todo_n: td.n,
                                    todo_text: td.text.clone(),
                                    agent: td.agent.clone(),
                                    agent_status: matched_agent.and_then(|a| a.status.clone()),
                                    phase: td.phase.clone(),
                                    progress_note: td.progress_note.clone(),
                                    last_heartbeat: td.last_heartbeat.clone(),
                                    stale_sec: age_sec,
                                    liveness: TodoLiveness::UnreportedIdle,
                                    reason,
                                });
                            } else if td.liveness == Some(TodoLiveness::Stalled)
                                || (is_stale && !agent_has_active_child)
                            {
                                td.liveness = Some(TodoLiveness::Stalled);
                                let reason = match age_sec {
                                    Some(age) if age >= threshold_sec => format!(
                                        "Heartbeat stale for {age}s (threshold {threshold_sec}s)"
                                    ),
                                    _ => "Todo marked stalled".to_string(),
                                };
                                stalled_todos.push(TrackingAlert {
                                    kind: "stalled".to_string(),
                                    issue_id: issue.id,
                                    issue_title: issue.title.clone(),
                                    todo_n: td.n,
                                    todo_text: td.text.clone(),
                                    agent: td.agent.clone(),
                                    agent_status: matched_agent.and_then(|a| a.status.clone()),
                                    phase: td.phase.clone(),
                                    progress_note: td.progress_note.clone(),
                                    last_heartbeat: td.last_heartbeat.clone(),
                                    stale_sec: age_sec,
                                    liveness: TodoLiveness::Stalled,
                                    reason,
                                });
                            } else {
                                td.liveness = Some(TodoLiveness::Active);
                            }
                        } else if td.liveness.is_none() {
                            td.liveness = Some(TodoLiveness::Active);
                        }
                        working.push(td);
                    }
                    "ask" => {
                        td.liveness = Some(TodoLiveness::WaitingHuman);
                        ask_count += 1;
                        working.push(td);
                    }
                    "done" | "dropped" => {
                        td.liveness = Some(TodoLiveness::Completed);
                        done.push(td);
                    }
                    "wait" | "blocked" => {
                        td.liveness = Some(td.liveness.unwrap_or(TodoLiveness::WaitingHuman));
                        remaining.push(td);
                    }
                    _ => {
                        td.liveness = Some(td.liveness.unwrap_or(TodoLiveness::Queued));
                        remaining.push(td);
                    }
                }
            }

            let working_count = working.len();
            let remaining_count = remaining.len();
            let done_count = done.len();
            summary.working_count += working_count;
            summary.remaining_count += remaining_count;
            summary.done_count += done_count;
            summary.ask_count += ask_count;

            issues_out.push(IssueTracking {
                id: issue.id,
                title: issue.title,
                status: issue.status,
                by: issue.by,
                created: issue.created,
                updated: issue.updated,
                closed: issue.closed,
                acked_at: issue.acked_at,
                working_count,
                remaining_count,
                done_count,
                ask_count,
                working,
                remaining,
                done,
            });
        }

        let untracked_agents: Vec<RuntimeAgent> = all_agents
            .into_iter()
            .filter(|a| {
                if !is_agent_active_status(a.status.as_deref()) {
                    return false;
                }
                if a.role
                    .as_deref()
                    .is_some_and(|r| r.trim().eq_ignore_ascii_case("root"))
                {
                    return false;
                }
                let is_tracked = tracked_agents.contains(&a.uri)
                    || (a.runtime == "herdr"
                        && a.address
                            .as_deref()
                            .is_some_and(|addr| tracked_agents.contains(addr)));
                !is_tracked
            })
            .collect();

        summary.issues_total = issues_out.len();
        summary.errored_count = errored_todos.len();
        summary.stalled_count = stalled_todos.len();
        summary.unreported_idle_count = unreported_idle_todos.len();
        summary.untracked_agents_count = untracked_agents.len();

        Ok(TrackingOverview {
            status_filter,
            stale_sec: threshold_sec,
            summary,
            issues: issues_out,
            errored_todos,
            stalled_todos,
            unreported_idle_todos,
            untracked_agents,
            time: now_iso(),
        })
    }

    // ---------- Lossless Idempotent Herdr .state Import / Export ----------

    pub async fn import_herdr_state(&self, payload: HerdrStateSnapshot) -> Result<ImportResponse, HubError> {
        let mut tx = self.begin_write().await?;
        let mut imported = ImportStats::default();
        let ts = now_iso();

        if let Some(doc) = payload.issues.as_ref().and_then(Value::as_object) {
            if let Some(next_v) = val_i64(doc, "next") {
                let cur = Self::get_meta_tx(&mut tx, "issues_next").await?.and_then(|v| v.as_i64()).unwrap_or(1);
                Self::set_meta_tx(&mut tx, "issues_next", &json!(cur.max(next_v))).await?;
            }
            for it in doc.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let Some(id) = val_i64(it, "id") else { continue; };
                Self::upsert_issue_row_tx(&mut tx, id, it, None, true).await?;
                imported.issues += 1;
                for td in it.get("todos").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                    let Some(n) = val_i64(td, "n") else { continue; };
                    Self::upsert_todo_row_tx(&mut tx, id, n, td, None).await?;
                    imported.todos += 1;
                }
            }
        }

        if let Some(doc) = payload.questions.as_ref().and_then(Value::as_object) {
            if let Some(next_v) = val_i64(doc, "next") {
                let cur = Self::get_meta_tx(&mut tx, "questions_next").await?.and_then(|v| v.as_i64()).unwrap_or(1);
                Self::set_meta_tx(&mut tx, "questions_next", &json!(cur.max(next_v))).await?;
            }
            for q in doc.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let Some(id) = val_i64(q, "id") else { continue; };
                Self::upsert_question_row_tx(&mut tx, id, q, None).await?;
                imported.questions += 1;
            }
        }

        if let Some(doc) = payload.docs.as_ref().and_then(Value::as_object) {
            for d in doc.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let Some(raw_path) = val_str(d, "path").or_else(|| val_str(d, "id")) else { continue; };
                let inserted_ans = Self::upsert_doc_row_tx(&mut tx, &normalize_doc_path(&raw_path), d, None).await?;
                imported.docs += 1;
                if inserted_ans {
                    imported.doc_answers += 1;
                }
            }
        }

        if let Some(doc) = payload.baton.as_ref().and_then(Value::as_object) {
            let mut cfg = doc.clone();
            let log = cfg.remove("log");
            Self::set_meta_tx(&mut tx, "baton_config", &Value::Object(cfg)).await?;
            for entry in log.as_ref().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let (_, inserted) = Self::upsert_baton_row_tx(&mut tx, entry, None).await?;
                if inserted {
                    imported.baton_log += 1;
                }
            }
        }

        if let Some(intake) = payload.inquiry_intake.as_ref().and_then(Value::as_object) {
            let mut cfg = intake.clone();
            let seen = cfg.remove("seen");
            Self::set_meta_tx(&mut tx, "inquiry_config", &Value::Object(cfg)).await?;
            for (iid, entry) in seen.as_ref().and_then(Value::as_object).into_iter().flatten() {
                if let Some(obj) = entry.as_object() {
                    Self::upsert_inquiry_row_tx(&mut tx, iid, obj, None, &ts).await?;
                    imported.inquiries_seen += 1;
                }
            }
        }

        let ev = Self::log_event_tx(&mut tx, "import.herdr_state", Some("system"), Some("herdr-state"), None, serde_json::to_value(&imported).ok()).await?;
        tx.commit().await?;
        self.publish_event(ev);
        Ok(ImportResponse { ok: true, imported, counts: self.get_counts().await? })
    }

    pub async fn export_herdr_state(&self) -> Result<HerdrStateSnapshot, HubError> {
        let mut tx = self.pool.begin().await?;
        let mut baton_cfg = Self::get_meta_tx(&mut tx, "baton_config")
            .await?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(default_baton_cfg);
        let baton_rows = sqlx::query("SELECT * FROM baton_log ORDER BY id ASC").fetch_all(&mut *tx).await?;
        baton_cfg.insert("log".into(), serde_json::to_value(baton_rows.iter().map(|r| Self::row_to_baton(r, false)).collect::<Vec<_>>())?);

        let mut inquiry_cfg = Self::get_meta_tx(&mut tx, "inquiry_config").await?.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        let inquiry_rows = sqlx::query("SELECT * FROM inquiries_seen ORDER BY iid ASC").fetch_all(&mut *tx).await?;
        let mut seen = Map::new();
        for r in &inquiry_rows {
            seen.insert(r.get("iid"), serde_json::to_value(Self::row_to_inquiry(r, false))?);
        }
        inquiry_cfg.insert("seen".into(), Value::Object(seen));

        let issues = Self::list_issues_tx(&mut tx, None).await?;
        let questions = Self::list_questions_tx(&mut tx, None).await?;
        let docs = Self::list_docs_tx(&mut tx).await?;
        tx.commit().await?;

        Ok(HerdrStateSnapshot {
            issues: Some(serde_json::to_value(issues)?),
            questions: Some(serde_json::to_value(questions)?),
            docs: Some(serde_json::to_value(docs)?),
            baton: Some(Value::Object(baton_cfg)),
            inquiry_intake: Some(Value::Object(inquiry_cfg)),
        })
    }
}

#[cfg(test)]
mod doc_answer_tests {
    use super::*;

    #[test]
    fn same_doc_path_normalizes_slashes_windows_case_and_wsl_unc() {
        assert!(same_doc_path(
            "C:/Users/<user>/docs/o-mode/mockups/MOCK-006.html",
            r"c:\users\<user>\docs\o-mode\mockups\MOCK-006.html"
        ));
        assert!(same_doc_path(
            "//wsl.localhost/Ubuntu-24.04/path/to/repo/docs/o-mode/mockups/MOCK-011.html",
            "/path/to/repo/docs/o-mode/mockups/MOCK-011.html"
        ));
        assert!(same_doc_path(
            r"\\wsl$\Ubuntu-24.04\path\to\repo\docs\DEC-001.html",
            "/path/to/repo/docs/DEC-001.html"
        ));
        assert!(!same_doc_path(
            "C:/Users/<user>/docs/o-mode/mockups/MOCK-006-a.html",
            "/path/to/other/docs/o-mode/mockups/MOCK-006-b.html"
        ));
    }

    #[test]
    fn parse_decision_lines_and_choice_values() {
        let (lines, note) = parse_decision_lines(
            "[o-mode MOCK-006] 답변\nD1: 1 (1안 — 간략)\nD2: 기타 — 커스텀 안\n추가 지시: 폰트 크게",
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], ("D1".to_string(), "1 (1안 — 간략)".to_string()));
        assert_eq!(lines[1], ("D2".to_string(), "기타 — 커스텀 안".to_string()));
        assert_eq!(note.as_deref(), Some("폰트 크게"));

        let opts = json!(["1안 — 간략", "2안 — 상세"]);
        assert_eq!(
            parse_choice_value(Some(&opts), "1 (1안 — 간략)"),
            (Some(1), "1안 — 간략".to_string(), "1 (1안 — 간략)".to_string())
        );
        assert_eq!(
            parse_choice_value(Some(&opts), "기타 — 커스텀 안"),
            (None, "커스텀 안".to_string(), "기타 — 커스텀 안".to_string())
        );
        assert_eq!(
            parse_choice_value(Some(&opts), "2년 보관"),
            (None, "2년 보관".to_string(), "기타 — 2년 보관".to_string())
        );
    }
}
