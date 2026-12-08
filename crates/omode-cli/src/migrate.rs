use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use omode_common::{
    HerdrStateSnapshot, ImportResponse, ImportStats, TableCounts, expand_home, load_local_config,
    normalize_doc_path,
};
use serde::Serialize;
use serde_json::Value;

use crate::hub::HubClient;

const STATE_FILES: &[(&str, &str)] = &[
    ("issues", "issues.json"),
    ("questions", "questions.json"),
    ("docs", "docs.json"),
    ("baton", "baton.json"),
    ("inquiryIntake", "inquiry-intake.json"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MigrateMode {
    DryRun,
    Apply,
    Verify,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct StateSummary {
    pub issues: usize,
    pub todos: usize,
    pub questions: usize,
    pub docs: usize,
    pub doc_answers: usize,
    pub baton_log: usize,
    pub inquiries_seen: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateReport {
    pub mode: MigrateMode,
    pub ok: bool,
    pub state_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_url: Option<String>,
    pub files: Vec<String>,
    pub source_counts: StateSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported: Option<ImportStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_counts: Option<TableCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_export_counts: Option<StateSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diffs: Vec<String>,
}

pub fn resolve_herdr_state_dir(
    state_dir: Option<&str>,
    config_path: Option<&str>,
) -> Result<PathBuf> {
    if let Some(d) = state_dir {
        return Ok(expand_home(d));
    }
    if let Ok(env_dir) = std::env::var("OMODE_HERDR_STATE_DIR")
        && !env_dir.trim().is_empty()
    {
        return Ok(expand_home(&env_dir));
    }
    let (_, local) = load_local_config(config_path)?;
    if let Some(herdr) = local.targets.herdr {
        if let Some(sd) = herdr.state_dir {
            return Ok(expand_home(&sd));
        }
        if let Some(rd) = herdr.roles_dir {
            let p = expand_home(&rd);
            if let Some(grandparent) = p.parent().and_then(|x| x.parent()) {
                return Ok(grandparent.join(".state"));
            }
        }
    }
    bail!("Could not resolve Herdr .state directory. Pass --state-dir <path>.")
}

pub fn read_herdr_state_dir(state_dir: &Path) -> Result<(Vec<String>, HerdrStateSnapshot)> {
    if !state_dir.exists() {
        bail!("Herdr .state directory does not exist: {}", state_dir.display());
    }
    let mut files = Vec::new();
    let mut snapshot = HerdrStateSnapshot::default();
    for &(key, filename) in STATE_FILES {
        let full = state_dir.join(filename);
        if full.exists() {
            let raw = fs::read_to_string(&full)
                .with_context(|| format!("failed reading {}", full.display()))?;
            let val: Value = serde_json::from_str(&raw)
                .with_context(|| format!("failed parsing JSON {}", full.display()))?;
            files.push(key.to_string());
            match key {
                "issues" => snapshot.issues = Some(val),
                "questions" => snapshot.questions = Some(val),
                "docs" => snapshot.docs = Some(val),
                "baton" => snapshot.baton = Some(val),
                "inquiryIntake" => snapshot.inquiry_intake = Some(val),
                _ => {}
            }
        }
    }
    Ok((files, snapshot))
}

pub fn summarize_herdr_state(snap: &HerdrStateSnapshot) -> StateSummary {
    let issues_arr = snap
        .issues
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array());
    let issues = issues_arr.map_or(0, Vec::len);
    let todos = issues_arr.map_or(0, |arr| {
        arr.iter()
            .map(|it| {
                it.get("todos")
                    .and_then(|v| v.as_array())
                    .map_or(0, Vec::len)
            })
            .sum()
    });
    let questions = snap
        .questions
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let docs_arr = snap
        .docs
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array());
    let docs = docs_arr.map_or(0, Vec::len);
    let doc_answers = docs_arr.map_or(0, |arr| {
        arr.iter()
            .filter(|d| {
                d.get("lastAnswer")
                    .and_then(|la| la.get("text"))
                    .and_then(|t| t.as_str())
                    .is_some_and(|s| !s.is_empty())
            })
            .count()
    });
    let baton_log = snap
        .baton
        .as_ref()
        .and_then(|v| v.get("log"))
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let inquiries_seen = snap
        .inquiry_intake
        .as_ref()
        .and_then(|v| v.get("seen"))
        .and_then(|v| v.as_object())
        .map_or(0, |m| m.len());

    StateSummary {
        issues,
        todos,
        questions,
        docs,
        doc_answers,
        baton_log,
        inquiries_seen,
    }
}

fn canonicalize(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize(v)))
                .collect();
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize).collect()),
        other => other.clone(),
    }
}

fn field_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    let va = a.unwrap_or(&Value::Null);
    let vb = b.unwrap_or(&Value::Null);
    canonicalize(va) == canonicalize(vb)
}

pub fn verify_herdr_state(
    source: &HerdrStateSnapshot,
    exported: &HerdrStateSnapshot,
) -> (StateSummary, StateSummary, Vec<String>) {
    let src_counts = summarize_herdr_state(source);
    let exp_counts = summarize_herdr_state(exported);
    let mut diffs = Vec::new();

    for (name, s, e) in [
        ("issues", src_counts.issues, exp_counts.issues),
        ("todos", src_counts.todos, exp_counts.todos),
        ("questions", src_counts.questions, exp_counts.questions),
        ("docs", src_counts.docs, exp_counts.docs),
        ("baton_log", src_counts.baton_log, exp_counts.baton_log),
        (
            "inquiries_seen",
            src_counts.inquiries_seen,
            exp_counts.inquiries_seen,
        ),
    ] {
        if s != e {
            diffs.push(format!("count mismatch for {name}: source={s} hub={e}"));
        }
    }

    // Issues + TODOs
    let exp_issues: HashMap<i64, &Value> = exported
        .issues
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|i| i.get("id").and_then(|v| v.as_i64()).map(|id| (id, i)))
        .collect();
    if let Some(items) = source
        .issues
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
    {
        for s in items {
            let id = s.get("id").and_then(|v| v.as_i64()).unwrap_or_default();
            let Some(&e) = exp_issues.get(&id) else {
                diffs.push(format!("issue #{id} missing in hub export"));
                continue;
            };
            for field in ["title", "status", "by", "created", "updated", "closed"] {
                if !field_eq(s.get(field), e.get(field)) {
                    diffs.push(format!("issue #{id}.{field} mismatch"));
                }
            }
            let s_todos = s
                .get("todos")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let e_todos = e
                .get("todos")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if s_todos.len() != e_todos.len() {
                diffs.push(format!(
                    "issue #{id} todos count mismatch: source={} hub={}",
                    s_todos.len(),
                    e_todos.len()
                ));
            }
            let e_todo_map: HashMap<i64, &Value> = e_todos
                .iter()
                .filter_map(|t| t.get("n").and_then(|v| v.as_i64()).map(|n| (n, t)))
                .collect();
            for st in s_todos {
                let n = st.get("n").and_then(|v| v.as_i64()).unwrap_or_default();
                let Some(&et) = e_todo_map.get(&n) else {
                    diffs.push(format!("issue #{id} todo #{n} missing in hub export"));
                    continue;
                };
                for field in [
                    "text",
                    "agent",
                    "state",
                    "qid",
                    "dropped",
                    "from",
                    "fromState",
                    "updated",
                ] {
                    if !field_eq(st.get(field), et.get(field)) {
                        diffs.push(format!("issue #{id} todo #{n}.{field} mismatch"));
                    }
                }
            }
        }
    }

    // Questions
    let exp_qs: HashMap<i64, &Value> = exported
        .questions
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|q| q.get("id").and_then(|v| v.as_i64()).map(|id| (id, q)))
        .collect();
    if let Some(items) = source
        .questions
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
    {
        for s in items {
            let id = s.get("id").and_then(|v| v.as_i64()).unwrap_or_default();
            let Some(&e) = exp_qs.get(&id) else {
                diffs.push(format!("question Q{id} missing in hub export"));
                continue;
            };
            for field in [
                "status", "ref", "from", "text", "rec", "issue", "todo", "doc", "created",
                "answered", "opts", "parts", "docs", "answer",
            ] {
                if !field_eq(s.get(field), e.get(field)) {
                    diffs.push(format!("question Q{id}.{field} mismatch"));
                }
            }
        }
    }

    // Docs
    let exp_docs: HashMap<String, &Value> = exported
        .docs
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|d| {
            d.get("path")
                .and_then(|v| v.as_str())
                .map(|p| (normalize_doc_path(p), d))
        })
        .collect();
    if let Some(items) = source
        .docs
        .as_ref()
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
    {
        for s in items {
            let p = s
                .get("path")
                .or_else(|| s.get("id"))
                .and_then(|v| v.as_str())
                .map(normalize_doc_path)
                .unwrap_or_default();
            let Some(&e) = exp_docs.get(&p) else {
                diffs.push(format!("doc {p} missing in hub export"));
                continue;
            };
            for field in [
                "id",
                "kind",
                "title",
                "state",
                "version",
                "author",
                "owner",
                "project",
                "created",
                "updated",
                "open",
                "checked",
                "lastAnswer",
            ] {
                if !field_eq(s.get(field), e.get(field)) {
                    diffs.push(format!("doc {p}.{field} mismatch"));
                }
            }
        }
    }

    // Baton
    if let Some(src_b) = &source.baton {
        let exp_b = exported.baton.as_ref();
        if src_b.get("on").and_then(|v| v.as_bool()).unwrap_or(false)
            != exp_b
                .and_then(|b| b.get("on"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            diffs.push("baton.on mismatch".into());
        }
        if !field_eq(src_b.get("rules"), exp_b.and_then(|b| b.get("rules"))) {
            diffs.push("baton.rules mismatch".into());
        }
        let log_key = |x: &Value| {
            format!(
                "{}|{}|{}|{}|{}",
                x.get("at").and_then(|v| v.as_str()).unwrap_or(""),
                x.get("from").and_then(|v| v.as_str()).unwrap_or(""),
                x.get("to").and_then(|v| v.as_str()).unwrap_or(""),
                x.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
                x.get("file").and_then(|v| v.as_str()).unwrap_or(""),
            )
        };
        let exp_log: HashMap<String, &Value> = exp_b
            .and_then(|b| b.get("log"))
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .map(|x| (log_key(x), x))
            .collect();
        if let Some(src_log) = src_b.get("log").and_then(|v| v.as_array()) {
            for s in src_log {
                let k = log_key(s);
                let Some(&e) = exp_log.get(&k) else {
                    diffs.push(format!("baton log entry missing: {k}"));
                    continue;
                };
                for field in ["model", "effort", "reason", "steps"] {
                    if !field_eq(s.get(field), e.get(field)) {
                        diffs.push(format!("baton log {k}.{field} mismatch"));
                    }
                }
            }
        }
    }

    // Inquiries Seen
    if let Some(src_seen) = source
        .inquiry_intake
        .as_ref()
        .and_then(|v| v.get("seen"))
        .and_then(|v| v.as_object())
    {
        let exp_seen = exported
            .inquiry_intake
            .as_ref()
            .and_then(|v| v.get("seen"))
            .and_then(|v| v.as_object());
        for (iid, s) in src_seen {
            let Some(e) = exp_seen.and_then(|m| m.get(iid)) else {
                diffs.push(format!("inquiry seen {iid} missing in hub export"));
                continue;
            };
            for field in [
                "status",
                "reason",
                "at",
                "oIssue",
                "terminal",
                "title",
                "url",
                "labels",
                "attachments",
            ] {
                if !field_eq(s.get(field), e.get(field)) {
                    diffs.push(format!("inquiry seen {iid}.{field} mismatch"));
                }
            }
        }
    }

    (src_counts, exp_counts, diffs)
}

pub async fn run_migrate(
    mode: MigrateMode,
    state_dir: Option<&str>,
    config_path: Option<&str>,
    hub_url: &str,
    token: Option<&str>,
) -> Result<MigrateReport> {
    let resolved_dir = resolve_herdr_state_dir(state_dir, config_path)?;
    let (files, snapshot) = read_herdr_state_dir(&resolved_dir)?;
    let source_counts = summarize_herdr_state(&snapshot);

    match mode {
        MigrateMode::DryRun => Ok(MigrateReport {
            mode,
            ok: true,
            state_dir: resolved_dir.display().to_string(),
            hub_url: None,
            files,
            source_counts,
            imported: None,
            hub_counts: None,
            hub_export_counts: None,
            diff_count: None,
            diffs: Vec::new(),
        }),
        MigrateMode::Apply => {
            let client = HubClient::new(hub_url, token)?;
            let res: ImportResponse = client.import_herdr_state(&snapshot).await?;
            Ok(MigrateReport {
                mode,
                ok: res.ok,
                state_dir: resolved_dir.display().to_string(),
                hub_url: Some(hub_url.to_string()),
                files,
                source_counts,
                imported: Some(res.imported),
                hub_counts: Some(res.counts),
                hub_export_counts: None,
                diff_count: None,
                diffs: Vec::new(),
            })
        }
        MigrateMode::Verify => {
            let client = HubClient::new(hub_url, token)?;
            let exported = client.export_herdr_state().await?;
            let (src_counts, exp_counts, diffs) = verify_herdr_state(&snapshot, &exported);
            let diff_count = diffs.len();
            Ok(MigrateReport {
                mode,
                ok: diff_count == 0,
                state_dir: resolved_dir.display().to_string(),
                hub_url: Some(hub_url.to_string()),
                files,
                source_counts: src_counts,
                imported: None,
                hub_counts: None,
                hub_export_counts: Some(exp_counts),
                diff_count: Some(diff_count),
                diffs,
            })
        }
    }
}
