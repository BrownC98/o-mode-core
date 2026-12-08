use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use omode_common::{
    AgentResolveResponse, AgentTodoSummary, BatonEntry, CreateIssueRequest, CrossViewIssue,
    CrossViewResponse, Doc, DocAnswer, DocDetail, DocsList, EventRecord, HandoffRequest,
    HandoffResponse, HealthResponse, HerdrStateSnapshot, HubStatusResponse, ImportResponse,
    ImportStats, InquiriesList, InquirySeen, Issue, IssuesList, OpenCounts, Question,
    QuestionsList, RuntimeAgent, RuntimeAgentStats, SUPPORTED_RUNTIMES, TableCounts, Todo,
    TodoInput, TodoWithIssue, UpdateIssueRequest, UpsertAgentRequest, normalize_doc_path,
    normalize_runtime, now_iso, parse_runtime_uri,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use thiserror::Error;

const ISSUE_KNOWN: &[&str] = &[
    "id", "title", "status", "by", "created", "updated", "closed", "allDone", "todos",
];
const TODO_KNOWN: &[&str] = &[
    "n", "text", "agent", "state", "updated", "qid", "dropped", "from", "fromState",
];
const QUESTION_KNOWN: &[&str] = &[
    "id", "status", "ref", "from", "text", "opts", "rec", "parts", "issue", "todo", "doc",
    "docs", "draftFiles", "answer", "created", "answered",
];
const DOC_KNOWN: &[&str] = &[
    "path", "id", "kind", "title", "state", "version", "open", "author", "owner", "project",
    "checked", "created", "updated", "lastAnswer",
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

#[derive(Clone)]
pub struct HubDb {
    pool: SqlitePool,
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

fn default_baton_cfg() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("on".into(), Value::Bool(false));
    m.insert("models".into(), json!({}));
    m.insert("rules".into(), json!({}));
    m
}

impl HubDb {
    pub async fn connect(db_path: &str) -> Result<Self, HubError> {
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
        Ok(Self { pool })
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

    async fn log_event_tx(
        tx: &mut Transaction<'_, Sqlite>,
        kind: &str,
        entity_type: Option<&str>,
        entity_id: Option<&str>,
        actor: Option<&str>,
        payload: Option<Value>,
    ) -> Result<i64, HubError> {
        let res = sqlx::query(
            "INSERT INTO events (kind, entity_type, entity_id, actor, payload_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(kind)
        .bind(entity_type)
        .bind(entity_id)
        .bind(actor)
        .bind(payload.map(|v| v.to_string()))
        .bind(now_iso())
        .execute(&mut **tx)
        .await?;
        Ok(res.last_insert_rowid())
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
        let sql = if preserve_created {
            "INSERT INTO issues (id, title, status, by_agent, created_at, updated_at, closed_at, all_done, extra_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title, status = excluded.status, by_agent = excluded.by_agent,
               created_at = excluded.created_at, updated_at = excluded.updated_at,
               closed_at = excluded.closed_at, all_done = excluded.all_done, extra_json = excluded.extra_json"
        } else {
            "INSERT INTO issues (id, title, status, by_agent, created_at, updated_at, closed_at, all_done, extra_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title, status = excluded.status, by_agent = excluded.by_agent,
               updated_at = excluded.updated_at, closed_at = excluded.closed_at,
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
        sqlx::query(
            "INSERT INTO todos (issue_id, n, text, agent, state, qid, dropped, from_agent, from_state, updated_at, extra_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(issue_id, n) DO UPDATE SET
               text = excluded.text, agent = excluded.agent, state = excluded.state,
               qid = excluded.qid, dropped = excluded.dropped, from_agent = excluded.from_agent,
               from_state = excluded.from_state, updated_at = excluded.updated_at, extra_json = excluded.extra_json",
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
        sqlx::query(
            "INSERT INTO docs (
               path, doc_id, kind, title, state, version, open_json,
               author, owner, project, checked_json, created_at, updated_at,
               last_answer_json, extra_json
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(path) DO UPDATE SET
               doc_id = excluded.doc_id, kind = excluded.kind, title = excluded.title,
               state = excluded.state, version = excluded.version, open_json = excluded.open_json,
               author = excluded.author, owner = excluded.owner, project = excluded.project,
               checked_json = excluded.checked_json, created_at = excluded.created_at,
               updated_at = excluded.updated_at, last_answer_json = excluded.last_answer_json,
               extra_json = excluded.extra_json",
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
            extra: parse_extra_map(r.get("extra_json")),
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
            sqlx::query("UPDATE issues SET status = 'closed', closed_at = ?, all_done = NULL, updated_at = ? WHERE id = ?")
                .bind(&ts)
                .bind(&ts)
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
        } else if has_open && status == "closed" {
            sqlx::query("UPDATE issues SET status = 'open', closed_at = NULL, all_done = NULL, updated_at = ? WHERE id = ?")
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
        Self::log_event_tx(
            &mut tx,
            "issue.upsert",
            Some("issue"),
            Some(&id.to_string()),
            input.by.as_deref(),
            Some(json!({ "title": input.title, "status": input.status.as_deref().unwrap_or("open") })),
        )
        .await?;
        tx.commit().await?;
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

        sqlx::query("UPDATE issues SET title = ?, status = ?, by_agent = ?, updated_at = ?, closed_at = ? WHERE id = ?")
            .bind(&next_title)
            .bind(&next_status)
            .bind(&next_by)
            .bind(&ts)
            .bind(&next_closed)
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
        Self::log_event_tx(&mut tx, "issue.update", Some("issue"), Some(&id.to_string()), patch.by.as_deref(), serde_json::to_value(&patch).ok()).await?;
        tx.commit().await?;
        self.get_issue(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))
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
        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;
        Self::settle_issue_tx(&mut tx, issue_id).await?;
        let row = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(n)
            .fetch_one(&mut *tx)
            .await?;
        let (status,): (String,) = sqlx::query_as("SELECT status FROM issues WHERE id = ?")
            .bind(issue_id)
            .fetch_one(&mut *tx)
            .await?;
        let todo = Self::row_to_todo(&row);
        Self::log_event_tx(
            &mut tx,
            "todo.upsert",
            Some("todo"),
            Some(&format!("{issue_id}/{n}")),
            todo.agent.as_deref(),
            Some(json!({ "text": todo.text, "state": todo.state })),
        )
        .await?;
        tx.commit().await?;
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
        let mut tx = self.begin_write().await?;
        let existing = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("todo_not_found", format!("Todo #{issue_id}/{todo_n} not found")))?;

        let ts = now_iso();
        let next_text: String = if obj.contains_key("text") {
            val_str(obj, "text").unwrap_or_default()
        } else {
            existing.get("text")
        };
        let next_agent: Option<String> = if obj.contains_key("agent") {
            val_str(obj, "agent")
        } else {
            existing.get("agent")
        };
        let next_state: String = if obj.contains_key("state") {
            val_str(obj, "state").unwrap_or_else(|| existing.get("state"))
        } else {
            existing.get("state")
        };
        let next_qid: Option<i64> = if obj.contains_key("qid") {
            val_i64(obj, "qid")
        } else {
            existing.get("qid")
        };
        let next_dropped: Option<i64> = if obj.contains_key("dropped") {
            val_bool_i64(obj, "dropped")
        } else {
            existing.get("dropped")
        };
        let next_from: Option<String> = if obj.contains_key("from") {
            val_str(obj, "from")
        } else {
            existing.get("from_agent")
        };
        let next_from_state: Option<String> = if obj.contains_key("fromState") {
            val_str(obj, "fromState")
        } else {
            existing.get("from_state")
        };
        let mut extra = parse_extra_map(existing.get("extra_json"));
        for (k, v) in obj {
            if !TODO_KNOWN.contains(&k.as_str()) {
                if v.is_null() {
                    extra.remove(k);
                } else {
                    extra.insert(k.clone(), v.clone());
                }
            }
        }
        sqlx::query(
            "UPDATE todos SET text = ?, agent = ?, state = ?, qid = ?, dropped = ?, from_agent = ?, from_state = ?, updated_at = ?, extra_json = ?
             WHERE issue_id = ? AND n = ?",
        )
        .bind(&next_text)
        .bind(&next_agent)
        .bind(&next_state)
        .bind(next_qid)
        .bind(next_dropped)
        .bind(&next_from)
        .bind(&next_from_state)
        .bind(&ts)
        .bind(map_to_extra_json(&extra))
        .bind(issue_id)
        .bind(todo_n)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE issues SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(issue_id)
            .execute(&mut *tx)
            .await?;
        Self::settle_issue_tx(&mut tx, issue_id).await?;
        Self::log_event_tx(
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
        Ok(TodoWithIssue { issue: issue_id, status, todo: Self::row_to_todo(&row) })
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
        Self::log_event_tx(&mut tx, "todo.delete", Some("todo"), Some(&format!("{issue_id}/{todo_n}")), None, None).await?;
        tx.commit().await?;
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
        Self::log_event_tx(
            &mut tx,
            "question.upsert",
            Some("question"),
            Some(&id.to_string()),
            val_str(obj, "from").as_deref(),
            Some(json!({ "status": val_str(obj, "status").unwrap_or_else(|| "open".into()) })),
        )
        .await?;
        tx.commit().await?;
        self.get_question(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))
    }

    pub async fn answer_question(&self, raw_id: &str, input: Value) -> Result<Question, HubError> {
        let id = parse_i64_id(raw_id, 'Q', "invalid_question_id")?;
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let force = obj.get("force").and_then(Value::as_bool).unwrap_or(false);
        let mut tx = self.begin_write().await?;
        let (status,) = sqlx::query_as::<_, (String,)>("SELECT status FROM questions WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))?;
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
        Self::log_event_tx(
            &mut tx,
            "question.answer",
            Some("question"),
            Some(&id.to_string()),
            answer.get("by").and_then(Value::as_str),
            Some(json!({ "choice": answer.get("choice") })),
        )
        .await?;
        tx.commit().await?;
        self.get_question(&id.to_string())
            .await?
            .ok_or_else(|| HubError::not_found("question_not_found", format!("Question Q{id} not found")))
    }

    // ---------- Docs & Doc Answers ----------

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
        if let Some(r) = sqlx::query("SELECT * FROM docs WHERE path = ?")
            .bind(&key)
            .fetch_optional(&mut **tx)
            .await?
        {
            return Ok(Some(r));
        }
        Ok(sqlx::query("SELECT * FROM docs WHERE doc_id = ? ORDER BY updated_at DESC LIMIT 1")
            .bind(id_or_path)
            .fetch_optional(&mut **tx)
            .await?)
    }

    async fn list_docs_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<DocsList, HubError> {
        let rows = sqlx::query("SELECT * FROM docs ORDER BY created_at ASC, path ASC")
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
        let mut merged = match sqlx::query("SELECT * FROM docs WHERE path = ?")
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
        Self::log_event_tx(
            &mut tx,
            "doc.upsert",
            Some("doc"),
            val_str(&merged, "id").as_deref().or(Some(&doc_path)),
            val_str(&merged, "owner").or_else(|| val_str(&merged, "author")).as_deref(),
            Some(json!({ "path": doc_path })),
        )
        .await?;
        let row = sqlx::query("SELECT * FROM docs WHERE path = ?")
            .bind(&doc_path)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Self::row_to_doc(&row))
    }

    pub async fn add_doc_answer(&self, id_or_path: &str, input: Value) -> Result<DocAnswer, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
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
        let to = val_str(obj, "to").or_else(|| existing.get("owner"));
        let by = val_str(obj, "by");

        let ts = now_iso();
        let mut last_answer = Map::new();
        last_answer.insert("at".into(), Value::String(val_str(obj, "at").unwrap_or_else(|| ts.clone())));
        last_answer.insert("to".into(), to.clone().map(Value::String).unwrap_or(Value::Null));
        last_answer.insert("text".into(), Value::String(text));
        if let Some(ref b) = by {
            last_answer.insert("by".into(), Value::String(b.clone()));
        }

        let (inserted, _) =
            Self::insert_doc_answer_tx(&mut tx, &doc_path, doc_id.as_deref(), &last_answer, Some(&ts)).await?;
        sqlx::query("UPDATE docs SET last_answer_json = ?, updated_at = ? WHERE path = ?")
            .bind(Value::Object(last_answer).to_string())
            .bind(&ts)
            .bind(&doc_path)
            .execute(&mut *tx)
            .await?;
        Self::log_event_tx(&mut tx, "doc.answer", Some("doc"), doc_id.as_deref().or(Some(&doc_path)), by.as_deref(), Some(json!({ "to": to }))).await?;
        tx.commit().await?;
        Ok(inserted)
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
                Self::log_event_tx(&mut tx, "baton.config", Some("baton"), Some("config"), None, Some(json!({ "on": cfg_val.get("on") }))).await?;
                tx.commit().await?;
                return Ok(json!({ "config": cfg_val }));
            }
        }
        let ts = now_iso();
        let (row, _) = Self::upsert_baton_row_tx(&mut tx, obj, Some(&ts)).await?;
        let id: i64 = row.get("id");
        Self::log_event_tx(
            &mut tx,
            "baton.log",
            Some("baton"),
            Some(&id.to_string()),
            val_str(obj, "from").as_deref(),
            Some(json!({ "to": val_str(obj, "to"), "kind": val_str(obj, "kind") })),
        )
        .await?;
        tx.commit().await?;
        Ok(serde_json::to_value(Self::row_to_baton(&row, true))?)
    }

    pub async fn delete_baton_entry(&self, raw_id: &str) -> Result<Value, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_baton_id")?;
        let mut tx = self.begin_write().await?;
        if sqlx::query("DELETE FROM baton_log WHERE id = ?").bind(id).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("baton_not_found", format!("Baton log #{id} not found")));
        }
        Self::log_event_tx(&mut tx, "baton.delete", Some("baton"), Some(&id.to_string()), None, None).await?;
        tx.commit().await?;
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
        Self::log_event_tx(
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
        Ok(Self::row_to_inquiry(&row, true))
    }

    pub async fn delete_inquiry(&self, iid: &str) -> Result<Value, HubError> {
        let key = iid.trim();
        let mut tx = self.begin_write().await?;
        if sqlx::query("DELETE FROM inquiries_seen WHERE iid = ?").bind(key).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("inquiry_not_found", format!("Inquiry {key} not found")));
        }
        Self::log_event_tx(&mut tx, "inquiry.delete", Some("inquiry"), Some(key), None, None).await?;
        tx.commit().await?;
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
        Self::log_event_tx(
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
        Self::log_event_tx(&mut tx, "agent.delete", Some("agent"), Some(&key), None, None).await?;
        tx.commit().await?;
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
        let doc_rows = sqlx::query("SELECT * FROM docs ORDER BY updated_at DESC, path ASC LIMIT ?")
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

        let event_id = Self::log_event_tx(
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
        tx.commit().await?;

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

        Self::log_event_tx(&mut tx, "import.herdr_state", Some("system"), Some("herdr-state"), None, serde_json::to_value(&imported).ok()).await?;
        tx.commit().await?;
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
