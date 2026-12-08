use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use omode_common::{
    BatonEntry, CreateIssueRequest, Doc, DocAnswer, DocDetail, DocsList, EventRecord,
    HealthResponse, HerdrStateSnapshot, ImportResponse, ImportStats, InquiriesList, InquirySeen,
    Issue, IssuesList, Question, QuestionsList, RuntimeAgent, TableCounts, Todo, TodoInput,
    TodoWithIssue, UpdateIssueRequest, UpsertAgentRequest, normalize_doc_path, now_iso,
    parse_runtime_uri,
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
    obj.get(key).map(|v| v.to_string())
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

    async fn get_meta(&self, key: &str) -> Result<Option<Value>, HubError> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value_json FROM meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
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
    ) -> Result<(), HubError> {
        sqlx::query(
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
        Ok(())
    }

    async fn next_id_tx(tx: &mut Transaction<'_, Sqlite>, table: &str, meta_key: &str) -> Result<i64, HubError> {
        let (max_id,): (i64,) = sqlx::query_as(&format!("SELECT COALESCE(MAX(id), 0) FROM {table}"))
            .fetch_one(&mut **tx)
            .await?;
        let from_meta = Self::get_meta_tx(tx, meta_key).await?.and_then(|v| v.as_i64()).unwrap_or(1);
        Ok((max_id + 1).max(from_meta))
    }

    async fn next_id(&self, table: &str, meta_key: &str) -> Result<i64, HubError> {
        let (max_id,): (i64,) = sqlx::query_as(&format!("SELECT COALESCE(MAX(id), 0) FROM {table}"))
            .fetch_one(&self.pool)
            .await?;
        let from_meta = self.get_meta(meta_key).await?.and_then(|v| v.as_i64()).unwrap_or(1);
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
        fallback_ts: &str,
        preserve_created: bool,
    ) -> Result<(), HubError> {
        let created = val_str(obj, "created").unwrap_or_else(|| fallback_ts.to_string());
        let updated = val_str(obj, "updated").unwrap_or_else(|| created.clone());
        let status = val_str(obj, "status").unwrap_or_else(|| "open".into());
        let closed = val_str(obj, "closed")
            .or_else(|| (!preserve_created && status == "closed").then(|| fallback_ts.to_string()));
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
        fallback_ts: &str,
    ) -> Result<(), HubError> {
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
        .bind(val_str(obj, "updated").unwrap_or_else(|| fallback_ts.to_string()))
        .bind(pick_extra(obj, TODO_KNOWN))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn upsert_question_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: i64,
        obj: &Map<String, Value>,
        fallback_ts: &str,
    ) -> Result<(), HubError> {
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
        .bind(val_str(obj, "created").unwrap_or_else(|| fallback_ts.to_string()))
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
        fallback_ts: &str,
    ) -> Result<bool, HubError> {
        let created = val_str(obj, "created").unwrap_or_else(|| fallback_ts.to_string());
        let updated = val_str(obj, "updated").unwrap_or_else(|| created.clone());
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
                Self::insert_doc_answer_tx(tx, doc_path, doc_id.as_deref(), ans).await?;
            return Ok(inserted);
        }
        Ok(false)
    }

    async fn upsert_baton_row_tx(
        tx: &mut Transaction<'_, Sqlite>,
        obj: &Map<String, Value>,
        fallback_ts: &str,
    ) -> Result<(SqliteRow, bool), HubError> {
        let at = val_str(obj, "at").unwrap_or_else(|| fallback_ts.to_string());
        let from = val_str(obj, "from");
        let to = val_str(obj, "to");
        let kind = val_str(obj, "kind");
        let file = val_str(obj, "file");
        let reason = val_str(obj, "reason");
        let dedup_key = sha256_json(&json!([at, from, to, kind, file, reason]));
        let (before,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM baton_log")
            .fetch_one(&mut **tx)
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
        let (after,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM baton_log")
            .fetch_one(&mut **tx)
            .await?;
        let row = sqlx::query("SELECT * FROM baton_log WHERE dedup_key = ?")
            .bind(&dedup_key)
            .fetch_one(&mut **tx)
            .await?;
        Ok((row, after > before))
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

    pub async fn list_issues(&self, status: Option<&str>) -> Result<IssuesList, HubError> {
        let issue_rows = match status {
            Some(s) => sqlx::query("SELECT * FROM issues WHERE status = ? ORDER BY id ASC")
                .bind(s)
                .fetch_all(&self.pool)
                .await?,
            None => sqlx::query("SELECT * FROM issues ORDER BY id ASC")
                .fetch_all(&self.pool)
                .await?,
        };
        let todo_rows = sqlx::query("SELECT * FROM todos ORDER BY issue_id ASC, n ASC")
            .fetch_all(&self.pool)
            .await?;
        let mut todo_map: HashMap<i64, Vec<Todo>> = HashMap::new();
        for tr in &todo_rows {
            todo_map.entry(tr.get("issue_id")).or_default().push(Self::row_to_todo(tr));
        }
        let items = issue_rows
            .iter()
            .map(|r| Self::row_to_issue(r, todo_map.remove(&r.get("id")).unwrap_or_default()))
            .collect();
        Ok(IssuesList { next: self.next_id("issues", "issues_next").await?, items })
    }

    pub async fn get_issue(&self, raw_id: &str) -> Result<Option<Issue>, HubError> {
        let id = parse_i64_id(raw_id, '#', "invalid_issue_id")?;
        let Some(row) = sqlx::query("SELECT * FROM issues WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let todos = sqlx::query("SELECT * FROM todos WHERE issue_id = ? ORDER BY n ASC")
            .bind(id)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(Self::row_to_todo)
            .collect();
        Ok(Some(Self::row_to_issue(&row, todos)))
    }

    pub async fn create_issue(&self, input: CreateIssueRequest) -> Result<Issue, HubError> {
        if input.title.trim().is_empty() {
            return Err(HubError::bad_request("missing_title", "Issue title is required"));
        }
        let mut tx = self.pool.begin().await?;
        let id = match input.id {
            Some(v) if v > 0 => v,
            Some(_) => return Err(HubError::bad_request("invalid_issue_id", "Issue id must be positive")),
            None => Self::next_id_tx(&mut tx, "issues", "issues_next").await?,
        };
        let ts = now_iso();
        let val = serde_json::to_value(&input)?;
        let obj = val.as_object().cloned().unwrap_or_default();
        Self::upsert_issue_row_tx(&mut tx, id, &obj, &ts, false).await?;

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
            Self::upsert_todo_row_tx(&mut tx, id, n, td_val.as_object().unwrap(), &ts).await?;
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
        let mut tx = self.pool.begin().await?;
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
        let mut tx = self.pool.begin().await?;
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
        Self::upsert_todo_row_tx(&mut tx, issue_id, n, val.as_object().unwrap(), &ts).await?;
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

    pub async fn update_todo(&self, raw_issue: &str, raw_todo: &str, patch: TodoInput) -> Result<TodoWithIssue, HubError> {
        let issue_id = parse_i64_id(raw_issue, '#', "invalid_issue_id")?;
        let todo_n = parse_i64_id(raw_todo, '#', "invalid_todo_id")?;
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query("SELECT * FROM todos WHERE issue_id = ? AND n = ?")
            .bind(issue_id)
            .bind(todo_n)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::not_found("todo_not_found", format!("Todo #{issue_id}/{todo_n} not found")))?;

        let ts = now_iso();
        let next_agent: Option<String> = patch.agent.clone().or_else(|| existing.get("agent"));
        sqlx::query(
            "UPDATE todos SET text = ?, agent = ?, state = ?, qid = ?, dropped = ?, from_agent = ?, from_state = ?, updated_at = ?
             WHERE issue_id = ? AND n = ?",
        )
        .bind(patch.text.clone().unwrap_or_else(|| existing.get("text")))
        .bind(&next_agent)
        .bind(patch.state.clone().unwrap_or_else(|| existing.get("state")))
        .bind(patch.qid.or_else(|| existing.get("qid")))
        .bind(patch.dropped.map(i64::from).or_else(|| existing.get("dropped")))
        .bind(patch.from.clone().or_else(|| existing.get("from_agent")))
        .bind(patch.from_state.clone().or_else(|| existing.get("from_state")))
        .bind(&ts)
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
            serde_json::to_value(&patch).ok(),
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
        let mut tx = self.pool.begin().await?;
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

    pub async fn list_questions(&self, status: Option<&str>) -> Result<QuestionsList, HubError> {
        let rows = match status {
            Some(s) => sqlx::query("SELECT * FROM questions WHERE status = ? ORDER BY id ASC")
                .bind(s)
                .fetch_all(&self.pool)
                .await?,
            None => sqlx::query("SELECT * FROM questions ORDER BY id ASC")
                .fetch_all(&self.pool)
                .await?,
        };
        Ok(QuestionsList {
            next: self.next_id("questions", "questions_next").await?,
            items: rows.iter().map(Self::row_to_question).collect(),
        })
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
        let mut tx = self.pool.begin().await?;
        let id = match obj.get("id") {
            Some(Value::Number(n)) => n.as_i64().filter(|&v| v > 0)
                .ok_or_else(|| HubError::bad_request("invalid_question_id", "Question id must be positive"))?,
            Some(Value::String(s)) => parse_i64_id(s, 'Q', "invalid_question_id")?,
            _ => Self::next_id_tx(&mut tx, "questions", "questions_next").await?,
        };
        let ts = now_iso();
        Self::upsert_question_row_tx(&mut tx, id, obj, &ts).await?;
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
        let mut tx = self.pool.begin().await?;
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

    async fn find_doc_row(&self, id_or_path: &str) -> Result<Option<SqliteRow>, HubError> {
        let key = normalize_doc_path(id_or_path);
        if let Some(r) = sqlx::query("SELECT * FROM docs WHERE path = ?")
            .bind(&key)
            .fetch_optional(&self.pool)
            .await?
        {
            return Ok(Some(r));
        }
        Ok(sqlx::query("SELECT * FROM docs WHERE doc_id = ? ORDER BY updated_at DESC LIMIT 1")
            .bind(id_or_path)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn list_docs(&self) -> Result<DocsList, HubError> {
        let rows = sqlx::query("SELECT * FROM docs ORDER BY created_at ASC, path ASC")
            .fetch_all(&self.pool)
            .await?;
        Ok(DocsList { items: rows.iter().map(Self::row_to_doc).collect() })
    }

    pub async fn get_doc(&self, id_or_path: &str) -> Result<Option<DocDetail>, HubError> {
        let Some(row) = self.find_doc_row(id_or_path).await? else { return Ok(None); };
        let doc = Self::row_to_doc(&row);
        let answers = sqlx::query("SELECT * FROM doc_answers WHERE doc_path = ? ORDER BY id ASC")
            .bind(&doc.path)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(Self::row_to_doc_answer)
            .collect();
        Ok(Some(DocDetail { doc, answers }))
    }

    pub async fn list_doc_answers(&self, id_or_path: &str) -> Result<Vec<DocAnswer>, HubError> {
        let Some(row) = self.find_doc_row(id_or_path).await? else { return Ok(Vec::new()); };
        let path: String = row.get("path");
        Ok(sqlx::query("SELECT * FROM doc_answers WHERE doc_path = ? ORDER BY id ASC")
            .bind(&path)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(Self::row_to_doc_answer)
            .collect())
    }

    async fn insert_doc_answer_tx(
        tx: &mut Transaction<'_, Sqlite>,
        doc_path: &str,
        doc_id: Option<&str>,
        answer: &Map<String, Value>,
    ) -> Result<(DocAnswer, bool), HubError> {
        let answered_at = val_str(answer, "at").unwrap_or_else(now_iso);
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
        let mut tx = self.pool.begin().await?;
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
        Self::upsert_doc_row_tx(&mut tx, &doc_path, &merged, &ts).await?;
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
        let existing = self
            .find_doc_row(id_or_path)
            .await?
            .ok_or_else(|| HubError::not_found("doc_not_found", format!("Doc not found: {id_or_path}")))?;
        let doc_path: String = existing.get("path");
        let doc_id: Option<String> = existing.get("doc_id");
        let to = val_str(obj, "to").or_else(|| existing.get("owner"));
        let by = val_str(obj, "by");

        let mut last_answer = Map::new();
        last_answer.insert("at".into(), Value::String(val_str(obj, "at").unwrap_or_else(now_iso)));
        last_answer.insert("to".into(), to.clone().map(Value::String).unwrap_or(Value::Null));
        last_answer.insert("text".into(), Value::String(text));
        if let Some(ref b) = by {
            last_answer.insert("by".into(), Value::String(b.clone()));
        }

        let mut tx = self.pool.begin().await?;
        let (inserted, _) = Self::insert_doc_answer_tx(&mut tx, &doc_path, doc_id.as_deref(), &last_answer).await?;
        sqlx::query("UPDATE docs SET last_answer_json = ?, updated_at = ? WHERE path = ?")
            .bind(Value::Object(last_answer).to_string())
            .bind(now_iso())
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
        let mut cfg = self
            .get_meta("baton_config")
            .await?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(default_baton_cfg);
        let rows = sqlx::query("SELECT * FROM baton_log ORDER BY id ASC")
            .fetch_all(&self.pool)
            .await?;
        cfg.insert("log".into(), serde_json::to_value(rows.iter().map(|r| Self::row_to_baton(r, true)).collect::<Vec<_>>())?);
        Ok(Value::Object(cfg))
    }

    pub async fn add_baton_entry(&self, input: Value) -> Result<Value, HubError> {
        let obj = input.as_object().ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
        let mut tx = self.pool.begin().await?;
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
        let (row, _) = Self::upsert_baton_row_tx(&mut tx, obj, &ts).await?;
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
        let mut tx = self.pool.begin().await?;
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
        let config = self.get_meta("inquiry_config").await?.unwrap_or_else(|| json!({}));
        let rows = sqlx::query("SELECT * FROM inquiries_seen ORDER BY iid ASC")
            .fetch_all(&self.pool)
            .await?;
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
        let mut tx = self.pool.begin().await?;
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
        let mut tx = self.pool.begin().await?;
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

    pub async fn list_agents(&self, runtime: Option<&str>, status: Option<&str>) -> Result<Vec<RuntimeAgent>, HubError> {
        let rows = match (runtime, status) {
            (Some(rt), Some(st)) => sqlx::query("SELECT * FROM runtime_agents WHERE runtime = ? AND status = ? ORDER BY uri ASC")
                .bind(rt).bind(st).fetch_all(&self.pool).await?,
            (Some(rt), None) => sqlx::query("SELECT * FROM runtime_agents WHERE runtime = ? ORDER BY uri ASC")
                .bind(rt).fetch_all(&self.pool).await?,
            (None, Some(st)) => sqlx::query("SELECT * FROM runtime_agents WHERE status = ? ORDER BY uri ASC")
                .bind(st).fetch_all(&self.pool).await?,
            (None, None) => sqlx::query("SELECT * FROM runtime_agents ORDER BY uri ASC")
                .fetch_all(&self.pool).await?,
        };
        Ok(rows.iter().map(Self::row_to_agent).collect())
    }

    pub async fn upsert_agent(&self, input: UpsertAgentRequest) -> Result<RuntimeAgent, HubError> {
        let parsed = parse_runtime_uri(&input.uri)
            .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
        if let Some(ref rt) = input.runtime
            && rt != &parsed.runtime
        {
            return Err(HubError::bad_request(
                "runtime_mismatch",
                format!("URI scheme {}:// does not match runtime {rt}", parsed.runtime),
            ));
        }
        if let Some(ref parent) = input.parent_uri {
            parse_runtime_uri(parent)
                .map_err(|e| HubError::bad_request("invalid_runtime_uri", e.to_string()))?;
        }
        let ts = now_iso();
        let status = input.status.unwrap_or_else(|| "active".into());
        let seen_at = input.seen_at.unwrap_or_else(|| ts.clone());
        let mut tx = self.pool.begin().await?;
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
        .bind(&input.address)
        .bind(&input.role)
        .bind(&input.program)
        .bind(&input.model)
        .bind(&input.effort)
        .bind(&status)
        .bind(&input.parent_uri)
        .bind(&input.project)
        .bind(input.meta.as_ref().map(ToString::to_string))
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
            Some(json!({ "runtime": parsed.runtime, "role": input.role, "status": status })),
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
        let key = uri.trim();
        let mut tx = self.pool.begin().await?;
        if sqlx::query("DELETE FROM runtime_agents WHERE uri = ?").bind(key).execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(HubError::not_found("agent_not_found", format!("Runtime agent not found: {key}")));
        }
        Self::log_event_tx(&mut tx, "agent.delete", Some("agent"), Some(key), None, None).await?;
        tx.commit().await?;
        Ok(json!({ "deleted": true, "uri": key }))
    }

    // ---------- Lossless Idempotent Herdr .state Import / Export ----------

    pub async fn import_herdr_state(&self, payload: HerdrStateSnapshot) -> Result<ImportResponse, HubError> {
        let mut tx = self.pool.begin().await?;
        let mut imported = ImportStats::default();
        let ts = now_iso();

        if let Some(doc) = payload.issues.as_ref().and_then(Value::as_object) {
            if let Some(next_v) = val_i64(doc, "next") {
                let cur = Self::get_meta_tx(&mut tx, "issues_next").await?.and_then(|v| v.as_i64()).unwrap_or(1);
                Self::set_meta_tx(&mut tx, "issues_next", &json!(cur.max(next_v))).await?;
            }
            for it in doc.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let Some(id) = val_i64(it, "id") else { continue; };
                Self::upsert_issue_row_tx(&mut tx, id, it, &ts, true).await?;
                imported.issues += 1;
                for td in it.get("todos").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                    let Some(n) = val_i64(td, "n") else { continue; };
                    Self::upsert_todo_row_tx(&mut tx, id, n, td, &ts).await?;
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
                Self::upsert_question_row_tx(&mut tx, id, q, &ts).await?;
                imported.questions += 1;
            }
        }

        if let Some(doc) = payload.docs.as_ref().and_then(Value::as_object) {
            for d in doc.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                let Some(raw_path) = val_str(d, "path").or_else(|| val_str(d, "id")) else { continue; };
                let inserted_ans = Self::upsert_doc_row_tx(&mut tx, &normalize_doc_path(&raw_path), d, &ts).await?;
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
                let (_, inserted) = Self::upsert_baton_row_tx(&mut tx, entry, &ts).await?;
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
        let mut baton_cfg = self
            .get_meta("baton_config")
            .await?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_else(default_baton_cfg);
        let baton_rows = sqlx::query("SELECT * FROM baton_log ORDER BY id ASC").fetch_all(&self.pool).await?;
        baton_cfg.insert("log".into(), serde_json::to_value(baton_rows.iter().map(|r| Self::row_to_baton(r, false)).collect::<Vec<_>>())?);

        let mut inquiry_cfg = self.get_meta("inquiry_config").await?.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        let inquiry_rows = sqlx::query("SELECT * FROM inquiries_seen ORDER BY iid ASC").fetch_all(&self.pool).await?;
        let mut seen = Map::new();
        for r in &inquiry_rows {
            seen.insert(r.get("iid"), serde_json::to_value(Self::row_to_inquiry(r, false))?);
        }
        inquiry_cfg.insert("seen".into(), Value::Object(seen));

        Ok(HerdrStateSnapshot {
            issues: Some(serde_json::to_value(self.list_issues(None).await?)?),
            questions: Some(serde_json::to_value(self.list_questions(None).await?)?),
            docs: Some(serde_json::to_value(self.list_docs().await?)?),
            baton: Some(Value::Object(baton_cfg)),
            inquiry_intake: Some(Value::Object(inquiry_cfg)),
        })
    }
}
