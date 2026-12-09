use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Extension, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use omode_common::public_check::{load_extra_denylist, scan_directory};
use omode_common::sync::{SyncMode, list_backups, restore_backup, run_sync};
use omode_common::{
    BatonPolicy, CreateIssueRequest, HandoffRequest, HerdrStateSnapshot, HookIngestRequest,
    INTRO_REQUIRED_PLACEHOLDERS, LoadedPolicy, LocalConfig, PaseoRoleMeta, ProgramsPolicy, Role,
    RolesDoc, StreamEvent,
    TodoInput, TodoProgressRequest, UpdateIssueRequest, UpsertAgentRequest, atomic_write_file,
    expand_home, home_dir, load_local_config, normalize_newlines, normalize_program, now_iso,
    validate_intro_template, validate_policy,
};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::{RwLock, broadcast};
use tokio_stream::wrappers::ReceiverStream;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::db::{HubDb, HubError};
use crate::ui_tree::{self, UiRuntimeCache};

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_SSE_KEEPALIVE_SECS: u64 = 20;
const DEFAULT_SSE_REPLAY_LIMIT: i64 = 500;
const MAX_SSE_REPLAY_LIMIT: i64 = 1000;
const CONSOLE_HTML: &str = include_str!("console.html");

#[derive(Clone, Copy)]
struct SseKeepAlive(Duration);

#[derive(Clone)]
pub struct AppState {
    pub db: HubDb,
    pub data_dir: String,
    pub token: Option<String>,
    pub policy_dir: PathBuf,
    pub require_read_auth: bool,
    pub roles_dir: Option<PathBuf>,
    pub repo_root: Option<PathBuf>,
    pub local_config_path: Option<PathBuf>,
    pub(crate) ui_cache: Arc<RwLock<UiRuntimeCache>>,
    /// Serializes every policy read-modify-write so concurrent edits never lose updates.
    pub(crate) policy_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(
        db: HubDb,
        data_dir: impl Into<String>,
        token: Option<String>,
        policy_dir: PathBuf,
    ) -> Self {
        let inferred_root = policy_dir
            .file_name()
            .is_some_and(|n| n == "policy")
            .then(|| policy_dir.parent().map(Path::to_path_buf))
            .flatten();
        let inferred_roles = inferred_root.as_ref().map(|r| r.join("roles"));
        Self {
            db,
            data_dir: data_dir.into(),
            token,
            policy_dir,
            require_read_auth: false,
            roles_dir: inferred_roles,
            repo_root: inferred_root,
            local_config_path: None,
            ui_cache: Arc::new(RwLock::new(UiRuntimeCache::default())),
            policy_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_require_read_auth(mut self, require_read_auth: bool) -> Self {
        self.require_read_auth = require_read_auth;
        self
    }

    pub fn with_roles_dir(mut self, roles_dir: Option<PathBuf>) -> Self {
        self.roles_dir = roles_dir;
        self
    }

    pub fn with_repo_root(mut self, repo_root: Option<PathBuf>) -> Self {
        self.repo_root = repo_root;
        self
    }

    pub fn with_local_config_path(mut self, local_config_path: Option<PathBuf>) -> Self {
        self.local_config_path = local_config_path;
        self
    }

    pub(crate) fn effective_token(&self) -> Option<&str> {
        self.token.as_deref().map(str::trim).filter(|t| !t.is_empty())
    }

    pub(crate) fn auth_mode(&self) -> &'static str {
        if self.effective_token().is_none() {
            "none"
        } else if self.require_read_auth {
            "strict"
        } else {
            "write-only"
        }
    }

    fn policy_overlay_dir(&self) -> PathBuf {
        PathBuf::from(&self.data_dir).join("policy")
    }

    fn roles_overlay_dir(&self) -> PathBuf {
        PathBuf::from(&self.data_dir).join("roles")
    }

    fn resolved_roles_dir(&self) -> PathBuf {
        self.roles_dir
            .clone()
            .or_else(|| self.policy_dir.parent().map(|p| p.join("roles")))
            .unwrap_or_else(|| PathBuf::from("roles"))
    }

    fn resolved_repo_root(&self) -> Option<PathBuf> {
        if let Some(ref r) = self.repo_root
            && r.exists()
        {
            return Some(r.clone());
        }
        if let Ok(env_root) = std::env::var("OMODE_CORE_ROOT")
            && !env_root.trim().is_empty()
        {
            let p = PathBuf::from(env_root.trim());
            if p.exists() {
                return Some(p);
            }
        }
        self.policy_dir
            .parent()
            .map(Path::to_path_buf)
            .filter(|p| p.join("policy").join("roles.json").exists())
    }

    fn resolved_local_config_path(&self) -> PathBuf {
        if let Some(ref p) = self.local_config_path {
            return p.clone();
        }
        if let Ok(env_cfg) = std::env::var("OMODE_LOCAL_CONFIG")
            && !env_cfg.trim().is_empty()
        {
            return expand_home(env_cfg.trim());
        }
        home_dir().join(".o-mode").join("local.json")
    }

    pub(crate) fn policy_dir_writable(&self) -> bool {
        let probe = self.policy_dir.join("roles.json");
        if probe.exists() {
            fs::OpenOptions::new().write(true).open(&probe).is_ok()
        } else {
            fs::metadata(&self.policy_dir)
                .map(|m| m.is_dir() && !m.permissions().readonly())
                .unwrap_or(false)
        }
    }

    fn roles_dir_writable(&self) -> bool {
        let dir = self.resolved_roles_dir();
        let probe = dir.join(format!(".write-probe-{}", std::process::id()));
        let ok = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&probe).is_ok();
        let _ = fs::remove_file(&probe);
        ok
    }

    fn policy_read_path(&self, name: &str) -> PathBuf {
        let overlay = self.policy_overlay_dir().join(format!("{name}.json"));
        if overlay.exists() {
            overlay
        } else {
            self.policy_dir.join(format!("{name}.json"))
        }
    }

    fn policy_intro_read_path(&self) -> (PathBuf, &'static str) {
        let overlay = self.policy_overlay_dir().join("intro.md");
        if overlay.exists() {
            (overlay, "data-overlay")
        } else {
            (self.policy_dir.join("intro.md"), "policy-dir")
        }
    }

    fn role_prompt_read_path(&self, key: &str) -> PathBuf {
        let overlay = self.roles_overlay_dir().join(format!("{key}.md"));
        if overlay.exists() {
            overlay
        } else {
            self.resolved_roles_dir().join(format!("{key}.md"))
        }
    }

    pub(crate) fn sync_capability(&self) -> (bool, Option<String>, Option<PathBuf>, Option<PathBuf>) {
        let cfg_path = self.resolved_local_config_path();
        if !cfg_path.exists() {
            return (
                false,
                Some(
                    "~/.o-mode/local.json 이 현재 환경(Docker 컨테이너 등)에 없어 직접 동기화를 실행할 수 없습니다. 호스트에서 omode-core sync --apply 를 실행하거나 local.json 과 대상 경로를 마운트하세요."
                        .to_string(),
                ),
                None,
                self.resolved_repo_root(),
            );
        }
        let Some(repo_root) = self.resolved_repo_root() else {
            return (
                false,
                Some("정책 저장소 루트(policy/roles.json)를 찾을 수 없습니다.".to_string()),
                Some(cfg_path),
                None,
            );
        };
        (true, None, Some(cfg_path), Some(repo_root))
    }
}

pub struct AppError(HubError);

impl From<HubError> for AppError {
    fn from(err: HubError) -> Self {
        Self(err)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self.0 {
            HubError::Http {
                status,
                code,
                message,
            } => {
                let code_status =
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                (code_status, Json(json!({ "error": code, "message": message }))).into_response()
            }
            other => {
                tracing::error!(error = %other, "internal hub error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "internal_error", "message": "Internal server error" })),
                )
                    .into_response()
            }
        }
    }
}

fn token_matches(provided: &str, expected: &str) -> bool {
    let p = provided.trim().as_bytes();
    let e = expected.as_bytes();
    p.len() == e.len() && bool::from(p.ct_eq(e))
}

pub(crate) fn is_authorized(headers: &HeaderMap, expected: &str) -> bool {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(token) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        && token_matches(token, expected)
    {
        return true;
    }
    if let Some(token) = headers.get("x-omode-token").and_then(|v| v.to_str().ok())
        && token_matches(token, expected)
    {
        return true;
    }
    false
}

fn is_read_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

async fn bearer_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, Response> {
    if let Some(expected) = state.effective_token() {
        let needs_auth = if is_read_method(req.method()) {
            state.require_read_auth
        } else {
            true
        };
        if needs_auth && !is_authorized(req.headers(), expected) {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "unauthorized",
                    "message": "Valid Bearer token required",
                    "writeAuthRequired": true,
                    "readAuthRequired": state.require_read_auth
                })),
            )
                .into_response());
        }
    }
    Ok(next.run(req).await)
}

#[derive(Deserialize)]
struct StatusQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
struct AgentQuery {
    runtime: Option<String>,
    status: Option<String>,
    project: Option<String>,
    uri: Option<String>,
}

#[derive(Deserialize)]
struct EventsQuery {
    limit: Option<i64>,
    kind: Option<String>,
}

#[derive(Deserialize)]
struct CrossViewQuery {
    runtime: Option<String>,
    status: Option<String>,
    project: Option<String>,
    docs_limit: Option<i64>,
    events_limit: Option<i64>,
}

#[derive(Deserialize)]
struct ResolveAgentQuery {
    uri: Option<String>,
}

#[derive(Deserialize)]
struct TrackingQuery {
    status: Option<String>,
    stale_sec: Option<i64>,
}

#[derive(Deserialize)]
struct EventsStreamQuery {
    after_id: Option<String>,
    token: Option<String>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
struct SyncStatusQuery {
    check: Option<bool>,
}

#[derive(Deserialize)]
struct SyncRequest {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    only: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RestoreRequest {
    backup: String,
}

#[derive(Deserialize)]
struct LocalConfigPatch {
    targets: HashMap<String, TargetToggle>,
}

#[derive(Deserialize)]
struct TargetToggle {
    enabled: bool,
}

fn stream_event_to_sse(ev: &StreamEvent) -> Event {
    let data = serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_string());
    Event::default()
        .id(ev.id.to_string())
        .event(ev.kind.clone())
        .data(data)
}

fn parse_event_cursor(raw: &str) -> Result<i64, HubError> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|&v| v >= 0)
        .ok_or_else(|| {
            HubError::bad_request(
                "invalid_after_id",
                format!("Invalid event cursor (expected non-negative integer): {raw}"),
            )
        })
}

#[derive(Deserialize)]
struct DocViewerQuery {
    p: Option<String>,
    id: Option<String>,
    token: Option<String>,
}

const DOC_VIEWER_INJECT_SCRIPT: &str = r#"<script data-omode-hub-doc="1">
(function(){
  function askText(){ var ev=new CustomEvent('o-mode:answer-text',{detail:{text:''}}); document.dispatchEvent(ev); return ev.detail.text; }
  function getToken(){
    try {
      var u=new URLSearchParams(location.search).get('token');
      if(u) return u.trim();
      return (sessionStorage.getItem('omode_hub_token')||'').trim();
    } catch(_){ return ''; }
  }
  function add(){
    var send=document.querySelector('.dn .dn-send'); if(!send) return false;
    if(send.querySelector('.omode-send')) return true;
    var b=document.createElement('button');
    b.type='button'; b.className='omode-send'; b.textContent='에이전트에게 보내기';
    function sync(){
      var has=!!askText();
      b.disabled=!has;
      b.title=has?'이 답을 문서를 맡은 에이전트에게 보냅니다':'고를 답이 없습니다 — 옵션을 고르거나 추가 지시를 쓰세요';
    }
    sync();
    document.addEventListener('change',function(){ setTimeout(sync,0); });
    document.addEventListener('input',function(){ setTimeout(sync,0); });
    document.addEventListener('click',function(e){ if(e.target!==b) setTimeout(sync,0); });
    send.appendChild(b);
    var msg=document.querySelector('.dn .dn-msg');
    b.addEventListener('click',function(){
      var text=askText();
      if(!text){ if(msg) msg.textContent='먼저 고르거나 의견을 쓰세요'; return; }
      b.disabled=true;
      var headers={'content-type':'application/json'};
      var tok=getToken();
      if(tok) headers['authorization']='Bearer '+tok;
      fetch('/api/v1/docs/answer',{method:'POST',headers:headers,body:JSON.stringify({path:window.OMODE_DOC,doc_id:window.OMODE_DOC_ID,text:text,by:'doc-viewer'})})
        .then(function(r){ return r.json().catch(function(){return {};}).then(function(j){ return {ok:r.ok,status:r.status,j:j}; }); })
        .then(function(res){
          if(res.ok){
            document.dispatchEvent(new CustomEvent('o-mode:answer-sent'));
            var rq=Array.isArray(res.j.resolved_questions)?res.j.resolved_questions:[];
            var suffix=rq.length?(' (질문 '+rq.map(function(id){return 'Q'+id;}).join(', ')+' 완료)'):'';
            if(msg) msg.textContent='보냈습니다 → '+(res.j.to||window.OMODE_DOC_ID||'에이전트')+suffix;
          } else if(res.status===401){
            if(msg) msg.textContent='인증 필요: 콘솔에서 OMODE_HUB_TOKEN 잠금 해제 후 다시 보내세요';
          } else {
            if(msg) msg.textContent='보내기 실패: '+(res.j.message||res.j.error||('HTTP '+res.status));
          }
          b.disabled=!askText();
        })
        .catch(function(e){ if(msg) msg.textContent='보내기 실패: '+e; b.disabled=!askText(); });
    });
    return true;
  }
  function start(){
    if(add()) return;
    var n=0,t=setInterval(function(){ if(add()||++n>40) clearInterval(t); },100);
  }
  if(document.readyState==='loading') document.addEventListener('DOMContentLoaded',function(){setTimeout(start,0);}); else setTimeout(start,0);
})();
</script>"#;

fn safe_js_json(val: &Value) -> String {
    serde_json::to_string(val)
        .unwrap_or_else(|_| "null".into())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

fn inject_doc_viewer_script(html: &str, doc_path: &str, doc_id: Option<&str>) -> String {
    let vars = format!(
        "<script>window.OMODE_DOC={};window.OMODE_DOC_ID={};</script>\n{}",
        safe_js_json(&Value::String(doc_path.to_string())),
        safe_js_json(&doc_id.map(|s| Value::String(s.to_string())).unwrap_or(Value::Null)),
        DOC_VIEWER_INJECT_SCRIPT,
    );
    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.rfind("</body>") {
        let mut out = String::with_capacity(html.len() + vars.len() + 2);
        out.push_str(&html[..pos]);
        out.push_str(&vars);
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{html}\n{vars}")
    }
}

async fn serve_doc(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DocViewerQuery>,
) -> Result<Response, AppError> {
    if state.require_read_auth
        && let Some(expected) = state.effective_token()
    {
        let query_ok = q
            .token
            .as_deref()
            .is_some_and(|t| token_matches(t, expected));
        if !query_ok && !is_authorized(&headers, expected) {
            return Ok((
                StatusCode::UNAUTHORIZED,
                [
                    (header::CACHE_CONTROL, "no-cache"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                Html("<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\"><body><h3>인증이 필요합니다</h3><p>OMODE_HUB_TOKEN이 필요합니다.</p></body></html>".to_string()),
            )
                .into_response());
        }
    }
    let key = q
        .p
        .as_deref()
        .or(q.id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HubError::bad_request("missing_doc_param", "Query parameter ?p=<path-or-id> is required"))?;
    let Some((doc, html_opt)) = state.db.get_doc_html(key).await? else {
        return Ok((
            StatusCode::NOT_FOUND,
            [
                (header::CACHE_CONTROL, "no-cache"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Html("<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\"><body><h3>문서를 찾을 수 없습니다</h3><p>요청한 문서가 허브에 등록되지 않았습니다.</p></body></html>".to_string()),
        )
            .into_response());
    };
    let Some(html) = html_opt.filter(|s| !s.trim().is_empty()) else {
        return Ok((
            StatusCode::NOT_FOUND,
            [
                (header::CACHE_CONTROL, "no-cache"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            Html("<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\"><body><h3>저장된 문서 HTML이 없습니다</h3><p>PUT /api/v1/docs/content 로 HTML 본문을 먼저 업로드하세요.</p></body></html>".to_string()),
        )
            .into_response());
    };
    let rendered = inject_doc_viewer_script(&html, &doc.path, doc.id.as_deref());
    Ok((
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Html(rendered),
    )
        .into_response())
}

async fn root_redirect() -> Redirect {
    Redirect::temporary("/console")
}

async fn serve_console() -> impl IntoResponse {
    (
        [
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Html(CONSOLE_HTML),
    )
}

async fn health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let token = state.effective_token();
    let auth_required = token.is_some();
    let authenticated = match token {
        Some(expected) => is_authorized(&headers, expected),
        None => true,
    };
    let mut h = state.db.get_health(&state.data_dir, auth_required).await?;
    h.write_auth_required = auth_required;
    h.read_auth_required = auth_required && state.require_read_auth;
    h.authenticated = authenticated;
    h.auth_mode = state.auth_mode().to_string();
    let status = if h.ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    Ok((status, Json(h)))
}

async fn auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let token = state.effective_token();
    let write_auth_required = token.is_some();
    let read_auth_required = write_auth_required && state.require_read_auth;
    let authenticated = match token {
        Some(expected) => is_authorized(&headers, expected),
        None => true,
    };
    let (sync_available, sync_reason, _, repo_root) = state.sync_capability();
    let policy_dir_writable = state.policy_dir_writable();
    Ok(Json(json!({
        "authRequired": write_auth_required,
        "writeAuthRequired": write_auth_required,
        "readAuthRequired": read_auth_required,
        "authenticated": authenticated,
        "authMode": state.auth_mode(),
        "policyWritable": true,
        "policyStorage": if policy_dir_writable { "policy-dir" } else { "data-overlay" },
        "syncAvailable": sync_available,
        "syncReason": sync_reason,
        "repoRootAvailable": repo_root.is_some(),
        "time": now_iso(),
    })))
}

pub(crate) fn read_policy_json(state: &AppState, name: &str) -> Result<Value, HubError> {
    let file_path = state.policy_read_path(name);
    let raw = fs::read_to_string(&file_path)
        .map_err(|_| HubError::not_found("policy_not_found", format!("Policy {name} not found")))?;
    serde_json::from_str(&raw).map_err(HubError::Json)
}

pub(crate) fn read_role_prompts(state: &AppState) -> Result<BTreeMap<String, String>, HubError> {
    let roles_val = read_policy_json(state, "roles")?;
    let roles_doc: RolesDoc = serde_json::from_value(roles_val).map_err(HubError::Json)?;
    let mut items = BTreeMap::new();
    for role in &roles_doc.roles {
        let path = state.role_prompt_read_path(&role.key);
        let body = fs::read_to_string(&path).unwrap_or_default();
        items.insert(role.key.clone(), body);
    }
    Ok(items)
}

pub(crate) fn read_ste_orwell(state: &AppState) -> Result<String, HubError> {
    let path = state.policy_dir.join("ste-orwell.md");
    fs::read_to_string(&path)
        .map_err(|_| HubError::not_found("policy_not_found", "ste-orwell.md not found"))
}

pub(crate) fn read_policy_intro(state: &AppState) -> Result<(String, &'static str), HubError> {
    let (path, storage) = state.policy_intro_read_path();
    let content = fs::read_to_string(&path)
        .map_err(|_| HubError::not_found("policy_not_found", "intro.md not found"))?;
    Ok((normalize_newlines(&content), storage))
}

async fn get_policy(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    if !matches!(name.as_str(), "roles" | "baton" | "programs") {
        return Err(
            HubError::not_found("policy_not_found", format!("Policy {name} not found")).into(),
        );
    }
    let val = read_policy_json(&state, &name)?;
    Ok(Json(val))
}

async fn get_policy_prompts(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let items = read_role_prompts(&state)?;
    Ok(Json(json!({ "items": items })))
}

async fn get_ste_orwell(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let content = read_ste_orwell(&state)?;
    Ok(Json(json!({ "content": content })))
}

#[derive(Deserialize)]
struct PutIntroRequest {
    content: String,
}

async fn get_policy_intro(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let (content, storage) = read_policy_intro(&state)?;
    Ok(Json(json!({
        "content": content,
        "placeholders": INTRO_REQUIRED_PLACEHOLDERS,
        "storage": storage
    })))
}

pub(crate) async fn save_policy_intro(state: &AppState, content: &str) -> Result<Value, HubError> {
    let _guard = state.policy_lock.lock().await;
    let clean = normalize_newlines(content);
    if let Err(msg) = validate_intro_template(&clean) {
        return Err(HubError::bad_request("policy_violation", msg));
    }
    let final_text = format!("{}\n", clean.trim());

    let storage = if state.policy_dir_writable() {
        let primary = state.policy_dir.join("intro.md");
        atomic_write_file(&primary, &final_text).map_err(|e| HubError::Http {
            status: 500,
            code: "policy_write_failed",
            message: format!("Failed writing policy intro: {e}"),
        })?;
        let overlay = state.policy_overlay_dir().join("intro.md");
        if overlay.exists() {
            let _ = fs::remove_file(&overlay);
        }
        "policy-dir"
    } else {
        let overlay = state.policy_overlay_dir().join("intro.md");
        atomic_write_file(&overlay, &final_text).map_err(|e| HubError::Http {
            status: 500,
            code: "policy_write_failed",
            message: format!("Failed writing policy intro overlay: {e}"),
        })?;
        "data-overlay"
    };

    state.ui_cache.write().await.last_sync_report = None;

    let ev = state
        .db
        .record_event(
            "policy.update",
            Some("policy"),
            Some("intro"),
            Some("console"),
            Some(json!({
                "policy": "intro",
                "storage": storage
            })),
        )
        .await?;

    Ok(json!({
        "ok": true,
        "name": "intro",
        "storage": storage,
        "eventId": ev.id,
        "content": final_text,
        "placeholders": INTRO_REQUIRED_PLACEHOLDERS
    }))
}

async fn put_policy_intro(
    State(state): State<AppState>,
    Json(payload): Json<PutIntroRequest>,
) -> Result<Json<Value>, AppError> {
    let res = save_policy_intro(&state, &payload.content).await?;
    Ok(Json(res))
}

pub(crate) async fn save_policy_doc(
    state: &AppState,
    name: &str,
    payload: Value,
) -> Result<Value, HubError> {
    let _guard = state.policy_lock.lock().await;
    save_policy_doc_locked(state, name, payload).await
}

/// Caller must hold `state.policy_lock`.
async fn save_policy_doc_locked(
    state: &AppState,
    name: &str,
    mut payload: Value,
) -> Result<Value, HubError> {
    if !matches!(name, "roles" | "baton" | "programs") {
        return Err(HubError::not_found(
            "policy_not_found",
            format!("Policy {name} not found"),
        ));
    }

    // Extract optional rolePrompts map before validating RolesDoc
    let role_prompts: Option<HashMap<String, String>> = if name == "roles" {
        payload
            .as_object_mut()
            .and_then(|o| o.remove("rolePrompts"))
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| {
                HubError::bad_request("invalid_prompts", format!("Invalid rolePrompts: {e}"))
            })?
    } else {
        None
    };

    // Load current sibling policy docs so full validate_policy runs
    let cur_roles: RolesDoc =
        serde_json::from_value(read_policy_json(state, "roles")?).map_err(HubError::Json)?;
    let cur_baton: BatonPolicy =
        serde_json::from_value(read_policy_json(state, "baton")?).map_err(HubError::Json)?;
    let cur_programs: ProgramsPolicy =
        serde_json::from_value(read_policy_json(state, "programs")?).map_err(HubError::Json)?;

    let (next_roles, next_baton, next_programs, normalized_value) = match name {
        "roles" => {
            let doc: RolesDoc = serde_json::from_value(payload.clone()).map_err(|e| {
                HubError::bad_request("invalid_policy_schema", format!("Invalid roles JSON: {e}"))
            })?;
            if let Some(ref prompts) = role_prompts {
                let valid_keys: HashSet<&str> = doc.roles.iter().map(|r| r.key.as_str()).collect();
                for k in prompts.keys() {
                    if !valid_keys.contains(k.as_str()) {
                        return Err(HubError::bad_request(
                            "invalid_role_key",
                            format!("Unknown role prompt key: {k}"),
                        ));
                    }
                }
            }
            let out_val = serde_json::to_value(&doc).map_err(HubError::Json)?;
            (doc.roles, cur_baton, cur_programs, out_val)
        }
        "baton" => {
            let baton: BatonPolicy = serde_json::from_value(payload.clone()).map_err(|e| {
                HubError::bad_request("invalid_policy_schema", format!("Invalid baton JSON: {e}"))
            })?;
            if baton.retry_minutes == 0 || baton.fallback_hours == 0 {
                return Err(HubError::bad_request(
                    "policy_violation",
                    "retryMinutes and fallbackHours must be >= 1",
                ));
            }
            if let Some(pats) = baton.extra.get("patterns").and_then(|v| v.as_object()) {
                for (prog, list) in pats {
                    if let Some(arr) = list.as_array() {
                        for (idx, item) in arr.iter().enumerate() {
                            let pat = item.as_str().ok_or_else(|| {
                                HubError::bad_request(
                                    "invalid_regex",
                                    format!("patterns.{prog}[{idx}] must be a string"),
                                )
                            })?;
                            if let Err(err) = RegexBuilder::new(pat).case_insensitive(true).build()
                            {
                                return Err(HubError::bad_request(
                                    "invalid_regex",
                                    format!("Invalid regex in patterns.{prog}[{}]: {err}", idx + 1),
                                ));
                            }
                        }
                    }
                }
            }
            let out_val = serde_json::to_value(&baton).map_err(HubError::Json)?;
            (cur_roles.roles, baton, cur_programs, out_val)
        }
        "programs" => {
            let progs: ProgramsPolicy = serde_json::from_value(payload.clone()).map_err(|e| {
                HubError::bad_request(
                    "invalid_policy_schema",
                    format!("Invalid programs JSON: {e}"),
                )
            })?;
            let cursor_alias = progs.aliases.get("cursor").and_then(|v| v.as_str());
            if cursor_alias != Some("grok") {
                return Err(HubError::bad_request(
                    "policy_violation",
                    "aliases.cursor must remain locked to \"grok\"",
                ));
            }
            for (k, v) in &progs.programs {
                let cmd = v
                    .get("command")
                    .and_then(|c| c.as_array())
                    .ok_or_else(|| {
                        HubError::bad_request(
                            "invalid_policy_schema",
                            format!("programs.{k}.command must be a non-empty string array"),
                        )
                    })?;
                if cmd.is_empty()
                    || !cmd
                        .iter()
                        .all(|a| a.as_str().is_some_and(|s| !s.trim().is_empty()))
                {
                    return Err(HubError::bad_request(
                        "invalid_policy_schema",
                        format!("programs.{k}.command must contain non-empty strings"),
                    ));
                }
            }
            let out_val = serde_json::to_value(&progs).map_err(HubError::Json)?;
            (cur_roles.roles, cur_baton, progs, out_val)
        }
        _ => unreachable!(),
    };

    let (intro_path, _) = state.policy_intro_read_path();
    let cur_intro = fs::read_to_string(&intro_path)
        .map(|s| normalize_newlines(&s))
        .map_err(|_| HubError::not_found("policy_not_found", "intro.md not found"))?;

    let loaded = LoadedPolicy {
        roles: next_roles,
        baton: next_baton,
        programs: next_programs,
        intro: cur_intro,
    };
    if let Err(err) = validate_policy(&loaded) {
        return Err(HubError::bad_request("policy_violation", err.to_string()));
    }

    let formatted = format!(
        "{}\n",
        serde_json::to_string_pretty(&normalized_value).map_err(HubError::Json)?
    );

    let storage = if state.policy_dir_writable() {
        let primary = state.policy_dir.join(format!("{name}.json"));
        atomic_write_file(&primary, &formatted).map_err(|e| HubError::Http {
            status: 500,
            code: "policy_write_failed",
            message: format!("Failed writing policy {name}: {e}"),
        })?;
        let overlay = state.policy_overlay_dir().join(format!("{name}.json"));
        if overlay.exists() {
            let _ = fs::remove_file(&overlay);
        }
        "policy-dir"
    } else {
        let overlay = state.policy_overlay_dir().join(format!("{name}.json"));
        atomic_write_file(&overlay, &formatted).map_err(|e| HubError::Http {
            status: 500,
            code: "policy_write_failed",
            message: format!("Failed writing policy overlay {name}: {e}"),
        })?;
        "data-overlay"
    };

    let mut prompts_saved = 0usize;
    if let Some(prompts) = role_prompts {
        let target_dir = if state.roles_dir_writable() {
            state.resolved_roles_dir()
        } else {
            state.roles_overlay_dir()
        };
        for (key, body) in prompts {
            let clean = body.replace("\r\n", "\n");
            let final_text = if clean.ends_with('\n') {
                clean
            } else {
                format!("{clean}\n")
            };
            let dest = target_dir.join(format!("{key}.md"));
            atomic_write_file(&dest, &final_text).map_err(|e| HubError::Http {
                status: 500,
                code: "policy_write_failed",
                message: format!("Failed writing role prompt {key}: {e}"),
            })?;
            // A stale overlay prompt would shadow the base file just written.
            let overlay = state.roles_overlay_dir().join(format!("{key}.md"));
            if dest != overlay && overlay.exists() {
                let _ = fs::remove_file(&overlay);
            }
            prompts_saved += 1;
        }
    }

    state.ui_cache.write().await.last_sync_report = None;

    let ev = state
        .db
        .record_event(
            "policy.update",
            Some("policy"),
            Some(name),
            Some("console"),
            Some(json!({
                "policy": name,
                "storage": storage,
                "promptsSaved": prompts_saved
            })),
        )
        .await?;

    Ok(json!({
        "ok": true,
        "name": name,
        "storage": storage,
        "promptsSaved": prompts_saved,
        "eventId": ev.id,
        "data": normalized_value
    }))
}

async fn put_policy(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let res = save_policy_doc(&state, &name, payload).await?;
    Ok(Json(res))
}

/// Role CRUD input. `text` is the Herdr CLI alias of `prompt`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct RoleInput {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub fallback: Option<String>,
    #[serde(default)]
    pub duty: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub paseo: Option<PaseoRoleMeta>,
}

fn non_blank(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn read_roles_doc(state: &AppState) -> Result<RolesDoc, HubError> {
    serde_json::from_value(read_policy_json(state, "roles")?).map_err(HubError::Json)
}

fn role_json(state: &AppState, role: &Role) -> Result<Value, HubError> {
    let mut v = serde_json::to_value(role).map_err(HubError::Json)?;
    let prompt = fs::read_to_string(state.role_prompt_read_path(&role.key)).unwrap_or_default();
    v["prompt"] = json!(prompt);
    Ok(v)
}

/// Create (`create = true`) or partially update one role.
/// All writes go through `save_policy_doc`.
pub(crate) async fn upsert_role(
    state: &AppState,
    key: &str,
    input: RoleInput,
    create: bool,
) -> Result<Value, HubError> {
    let _guard = state.policy_lock.lock().await;
    let mut doc = read_roles_doc(state)?;
    let exists = doc.roles.iter().any(|r| r.key == key);
    if create {
        let key_ok = key.len() <= 32
            && key.starts_with(|c: char| c.is_ascii_lowercase())
            && key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !key_ok {
            return Err(HubError::bad_request(
                "invalid_role_key",
                format!("Role key must match ^[a-z][a-z0-9-]{{0,31}}$: {key}"),
            ));
        }
        if exists {
            return Err(HubError::conflict("role_exists", format!("Role already exists: {key}")));
        }
        let name = non_blank(&input.name)
            .ok_or_else(|| HubError::bad_request("invalid_role", "name must not be blank"))?;
        let program = non_blank(&input.program)
            .ok_or_else(|| HubError::bad_request("invalid_role", "program must not be blank"))?;
        doc.roles.push(Role {
            key: key.to_string(),
            name,
            program: normalize_program(&program),
            model: String::new(),
            effort: String::new(),
            fallback: String::new(),
            duty: String::new(),
            paseo: PaseoRoleMeta::default(),
            body: String::new(),
        });
    } else if !exists {
        return Err(HubError::not_found("role_not_found", format!("Unknown role: {key}")));
    }

    let role = doc
        .roles
        .iter_mut()
        .find(|r| r.key == key)
        .ok_or_else(|| HubError::not_found("role_not_found", format!("Unknown role: {key}")))?;
    if input.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return Err(HubError::bad_request("invalid_role", "name must not be blank"));
    }
    if let Some(n) = non_blank(&input.name) {
        role.name = n;
    }
    if let Some(p) = non_blank(&input.program) {
        role.program = normalize_program(&p);
    }
    for (src, dst) in [
        (&input.model, &mut role.model),
        (&input.effort, &mut role.effort),
        (&input.fallback, &mut role.fallback),
        (&input.duty, &mut role.duty),
    ] {
        if let Some(v) = src {
            *dst = v.trim().to_string();
        }
    }
    if let Some(p) = input.paseo {
        role.paseo = p;
    }

    // New roles always get a prompt file, so a stale read-only base file never ghosts back.
    let prompt = input.prompt.or(input.text).or_else(|| create.then(String::new));
    let mut doc_val = serde_json::to_value(&doc).map_err(HubError::Json)?;
    if let Some(p) = prompt {
        doc_val["rolePrompts"] = json!({ key: p });
    }
    let saved = save_policy_doc_locked(state, "roles", doc_val).await?;
    let doc = read_roles_doc(state)?;
    let role = doc
        .roles
        .iter()
        .find(|r| r.key == key)
        .ok_or_else(|| HubError::Http {
            status: 500,
            code: "role_save_failed",
            message: format!("Role {key} missing after save"),
        })?;
    Ok(json!({ "ok": true, "role": role_json(state, role)?, "storage": saved["storage"] }))
}

/// Delete one role from roles.json and remove its prompt files.
pub(crate) async fn delete_role(state: &AppState, key: &str) -> Result<Value, HubError> {
    let _guard = state.policy_lock.lock().await;
    let mut doc = read_roles_doc(state)?;
    let before = doc.roles.len();
    doc.roles.retain(|r| r.key != key);
    if doc.roles.len() == before {
        return Err(HubError::not_found("role_not_found", format!("Unknown role: {key}")));
    }
    if doc.roles.is_empty() {
        return Err(HubError::bad_request("last_role", "Cannot delete the last role"));
    }
    let doc_val = serde_json::to_value(&doc).map_err(HubError::Json)?;
    let saved = save_policy_doc_locked(state, "roles", doc_val).await?;
    let _ = fs::remove_file(state.roles_overlay_dir().join(format!("{key}.md")));
    if state.roles_dir_writable() {
        let _ = fs::remove_file(state.resolved_roles_dir().join(format!("{key}.md")));
    }
    Ok(json!({ "ok": true, "deleted": key, "storage": saved["storage"] }))
}

async fn list_roles(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let doc = read_roles_doc(&state)?;
    let roles = doc
        .roles
        .iter()
        .map(|r| role_json(&state, r))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({ "count": roles.len(), "roles": roles })))
}

async fn get_role(
    State(state): State<AppState>,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let doc = read_roles_doc(&state)?;
    let role = doc
        .roles
        .iter()
        .find(|r| r.key == key)
        .ok_or_else(|| HubError::not_found("role_not_found", format!("Unknown role: {key}")))?;
    Ok(Json(role_json(&state, role)?))
}

async fn create_role(
    State(state): State<AppState>,
    Json(input): Json<RoleInput>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let key = input.key.as_deref().map(str::trim).unwrap_or("").to_string();
    let res = upsert_role(&state, &key, input, true).await?;
    Ok((StatusCode::CREATED, Json(res)))
}

async fn update_role(
    State(state): State<AppState>,
    AxumPath(key): AxumPath<String>,
    Json(input): Json<RoleInput>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(upsert_role(&state, &key, input, false).await?))
}

async fn remove_role(
    State(state): State<AppState>,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(delete_role(&state, &key).await?))
}

fn summarize_targets(cfg: &LocalConfig) -> Value {
    let herdr_on = cfg.targets.herdr.as_ref().is_some_and(|t| t.enabled != Some(false));
    let paseo_on = cfg.targets.paseo.as_ref().is_some_and(|t| t.enabled != Some(false));
    let loom_on = cfg.targets.loom.as_ref().is_some_and(|t| t.enabled != Some(false));
    let orca_on = cfg.targets.orca.as_ref().is_some_and(|t| t.enabled != Some(false));
    json!({
        "herdr": {
            "configured": cfg.targets.herdr.is_some(),
            "enabled": herdr_on,
            "path": cfg.targets.herdr.as_ref().and_then(|t| t.roles_dir.clone()).unwrap_or_default()
        },
        "paseo": {
            "configured": cfg.targets.paseo.is_some(),
            "enabled": paseo_on,
            "path": cfg.targets.paseo.as_ref().and_then(|t| t.plugin_dir.clone()).unwrap_or_default()
        },
        "loom": {
            "configured": cfg.targets.loom.is_some(),
            "enabled": loom_on,
            "path": cfg.targets.loom.as_ref().and_then(|t| t.db_path.clone()).unwrap_or_default()
        },
        "orca": {
            "configured": cfg.targets.orca.is_some(),
            "enabled": orca_on,
            "path": cfg.targets.orca.as_ref().and_then(|t| t.plugin_dir.clone()).unwrap_or_default()
        }
    })
}

pub(crate) async fn get_sync_status_value(
    state: &AppState,
    run_check: bool,
) -> Result<Value, HubError> {
    let (available, reason, cfg_path, repo_root) = state.sync_capability();
    if !available {
        return Ok(json!({
            "available": false,
            "reason": reason,
            "targets": {
                "herdr": { "configured": false, "enabled": false, "path": "" },
                "paseo": { "configured": false, "enabled": false, "path": "" },
                "loom": { "configured": false, "enabled": false, "path": "" },
                "orca": { "configured": false, "enabled": false, "path": "" }
            },
            "report": null
        }));
    }
    let cfg_str = cfg_path.as_ref().map(|p| p.to_string_lossy().to_string());
    let (_, local_cfg) = load_local_config(cfg_str.as_deref()).map_err(|e| {
        HubError::bad_request("local_config_error", format!("Failed to read local.json: {e}"))
    })?;
    let report = if run_check
        && let Some(ref root) = repo_root
    {
        match run_sync(root, cfg_str.as_deref(), SyncMode::Check, None).await {
            Ok(r) => Some(serde_json::to_value(r).map_err(HubError::Json)?),
            Err(e) => {
                tracing::warn!(error = %e, "sync check failed during status");
                None
            }
        }
    } else {
        None
    };

    Ok(json!({
        "available": true,
        "reason": null,
        "backupDir": local_cfg.backup_dir.clone().unwrap_or_else(|| "~/.o-mode/backups".into()),
        "targets": summarize_targets(&local_cfg),
        "report": report
    }))
}

async fn get_sync_status(
    State(state): State<AppState>,
    Query(q): Query<SyncStatusQuery>,
) -> Result<Json<Value>, AppError> {
    let val = get_sync_status_value(&state, q.check.unwrap_or(true)).await?;
    Ok(Json(val))
}

pub(crate) async fn execute_sync(
    state: &AppState,
    mode_str: &str,
    only_list: Option<Vec<String>>,
) -> Result<Value, HubError> {
    let (available, reason, cfg_path, repo_root) = state.sync_capability();
    if !available {
        return Err(HubError::Http {
            status: 422,
            code: "sync_unavailable",
            message: reason.unwrap_or_else(|| "Sync is unavailable in this environment".into()),
        });
    }
    let mode = match mode_str.trim().to_ascii_lowercase().as_str() {
        "dry-run" | "dry_run" | "dryrun" => SyncMode::DryRun,
        "check" => SyncMode::Check,
        "apply" => SyncMode::Apply,
        other => {
            return Err(HubError::bad_request(
                "invalid_sync_mode",
                format!("Unsupported sync mode '{other}' (expected check, dry-run, or apply)"),
            ));
        }
    };
    let only: Option<HashSet<String>> = only_list.map(|items| {
        items
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });
    if let Some(ref set) = only {
        for name in set {
            if !matches!(name.as_str(), "herdr" | "paseo" | "loom" | "orca") {
                return Err(HubError::bad_request(
                    "invalid_adapter",
                    format!("Unknown adapter '{name}'"),
                ));
            }
        }
    }

    let cfg_str = cfg_path.as_ref().map(|p| p.to_string_lossy().to_string());
    let root = repo_root.unwrap();
    let report = run_sync(&root, cfg_str.as_deref(), mode, only.as_ref())
        .await
        .map_err(|e| HubError::bad_request("sync_failed", e.to_string()))?;

    if matches!(mode, SyncMode::Apply) {
        state.ui_cache.write().await.last_sync_report = None;
    }

    let kind = match mode {
        SyncMode::Check => "sync.check",
        SyncMode::DryRun => "sync.dry_run",
        SyncMode::Apply => "sync.apply",
    };
    let _ = state
        .db
        .record_event(
            kind,
            Some("sync"),
            report.backup_root.as_deref(),
            Some("console"),
            Some(json!({
                "total": report.total,
                "changedCount": report.changed_count,
                "ok": report.ok
            })),
        )
        .await;

    serde_json::to_value(report).map_err(HubError::Json)
}

async fn post_sync(
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<Value>, AppError> {
    let val = execute_sync(&state, req.mode.as_deref().unwrap_or("dry-run"), req.only).await?;
    Ok(Json(val))
}

pub(crate) fn get_sync_backups_value(state: &AppState) -> Result<Value, HubError> {
    let (available, reason, cfg_path, _) = state.sync_capability();
    if !available {
        return Ok(json!({
            "available": false,
            "reason": reason,
            "backupDir": null,
            "items": []
        }));
    }
    let cfg_str = cfg_path.as_ref().map(|p| p.to_string_lossy().to_string());
    let list = list_backups(cfg_str.as_deref())
        .map_err(|e| HubError::bad_request("backups_error", e.to_string()))?;
    Ok(json!({
        "available": true,
        "backupDir": list.backup_dir,
        "items": list.items
    }))
}

async fn get_sync_backups(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let val = get_sync_backups_value(&state)?;
    Ok(Json(val))
}

pub(crate) async fn execute_sync_restore(
    state: &AppState,
    backup: &str,
) -> Result<Value, HubError> {
    let (available, reason, cfg_path, _) = state.sync_capability();
    if !available {
        return Err(HubError::Http {
            status: 422,
            code: "sync_unavailable",
            message: reason.unwrap_or_else(|| "Sync restore unavailable".into()),
        });
    }
    let cfg_str = cfg_path.as_ref().map(|p| p.to_string_lossy().to_string());
    let report = restore_backup(cfg_str.as_deref(), backup.trim())
        .await
        .map_err(|e| HubError::bad_request("restore_failed", e.to_string()))?;

    let _ = state
        .db
        .record_event(
            "sync.restore",
            Some("backup"),
            Some(&report.backup_id),
            Some("console"),
            Some(json!({ "restoredCount": report.restored_count })),
        )
        .await;

    state.ui_cache.write().await.last_sync_report = None;

    serde_json::to_value(report).map_err(HubError::Json)
}

async fn post_sync_restore(
    State(state): State<AppState>,
    Json(req): Json<RestoreRequest>,
) -> Result<Json<Value>, AppError> {
    let val = execute_sync_restore(&state, &req.backup).await?;
    Ok(Json(val))
}

pub(crate) async fn update_local_config_targets(
    state: &AppState,
    patch_targets: &HashMap<String, bool>,
) -> Result<Value, HubError> {
    let (available, reason, cfg_path, _) = state.sync_capability();
    if !available {
        return Err(HubError::Http {
            status: 422,
            code: "local_config_unavailable",
            message: reason.unwrap_or_else(|| "local.json unavailable".into()),
        });
    }
    let path = cfg_path.unwrap();
    let raw = fs::read_to_string(&path).map_err(|e| {
        HubError::bad_request("local_config_error", format!("Failed to read local.json: {e}"))
    })?;
    let mut doc: Value = serde_json::from_str(&raw).map_err(HubError::Json)?;
    let targets = doc
        .as_object_mut()
        .and_then(|o| o.get_mut("targets"))
        .and_then(|v| v.as_object_mut())
        .ok_or_else(|| HubError::bad_request("local_config_error", "local.json missing targets"))?;

    let mut changed = Vec::new();
    for (name, &enabled) in patch_targets {
        if !matches!(name.as_str(), "herdr" | "paseo" | "loom" | "orca") {
            return Err(HubError::bad_request(
                "invalid_adapter",
                format!("Unknown adapter '{name}'"),
            ));
        }
        if let Some(obj) = targets.get_mut(name).and_then(|v| v.as_object_mut()) {
            obj.insert("enabled".into(), json!(enabled));
            changed.push(format!("{name}={enabled}"));
        }
    }

    let formatted = format!(
        "{}\n",
        serde_json::to_string_pretty(&doc).map_err(HubError::Json)?
    );
    atomic_write_file(&path, &formatted).map_err(|e| HubError::Http {
        status: 500,
        code: "local_config_write_failed",
        message: format!("Failed writing local.json: {e}"),
    })?;

    state.ui_cache.write().await.last_sync_report = None;

    let (_, updated_cfg) = load_local_config(Some(&path.to_string_lossy()))
        .map_err(|e| HubError::bad_request("local_config_error", e.to_string()))?;
    let _ = state
        .db
        .record_event(
            "local_config.update",
            Some("local_config"),
            None,
            Some("console"),
            Some(json!({ "changed": changed })),
        )
        .await;

    Ok(json!({
        "ok": true,
        "targets": summarize_targets(&updated_cfg)
    }))
}

async fn put_local_config(
    State(state): State<AppState>,
    Json(patch): Json<LocalConfigPatch>,
) -> Result<Json<Value>, AppError> {
    let map: HashMap<String, bool> = patch
        .targets
        .into_iter()
        .map(|(k, v)| (k, v.enabled))
        .collect();
    let val = update_local_config_targets(&state, &map).await?;
    Ok(Json(val))
}

pub(crate) async fn execute_check_public(state: &AppState) -> Result<Value, HubError> {
    let (scan_root, scope) = match state.resolved_repo_root() {
        Some(root) if root.join("crates").exists() || root.join(".git").exists() => {
            (root, "repo".to_string())
        }
        Some(root) => (root, "container-policy".to_string()),
        None => (state.policy_dir.clone(), "policy-dir".to_string()),
    };

    let report = tokio::task::spawn_blocking(move || {
        let extra = load_extra_denylist(None);
        scan_directory(&scan_root, &extra)
    })
    .await
    .map_err(|e| HubError::Http {
        status: 500,
        code: "scan_task_failed",
        message: format!("check-public task failed: {e}"),
    })?;

    let checked_at = now_iso();
    let ok = report.findings.is_empty();
    let _ = state
        .db
        .record_event(
            "check_public.run",
            Some("security"),
            Some(&scope),
            Some("console"),
            Some(json!({
                "ok": ok,
                "scannedFiles": report.scanned_files,
                "extraRules": report.extra_rules,
                "findingsCount": report.findings.len()
            })),
        )
        .await;

    Ok(json!({
        "ok": ok,
        "scope": scope,
        "scannedFiles": report.scanned_files,
        "extraRules": report.extra_rules,
        "findings": report.findings,
        "checkedAt": checked_at
    }))
}

async fn post_check_public(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let val = execute_check_public(&state).await?;
    Ok(Json(val))
}

pub(crate) fn read_grok_config_value() -> Value {
    let cfg_path = home_dir().join(".grok").join("config.toml");
    let Ok(raw) = fs::read_to_string(&cfg_path) else {
        return json!({
            "available": false,
            "path": "~/.grok/config.toml",
            "permissionMode": null,
            "followUpBehavior": null,
            "ok": false,
            "reason": "~/.grok/config.toml 이 현재 환경에 없습니다."
        });
    };
    let mut in_ui = false;
    let mut permission_mode: Option<String> = None;
    let mut follow_up: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_ui = trimmed == "[ui]";
            continue;
        }
        if !in_ui || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if key == "permission_mode" {
                permission_mode = Some(val);
            } else if key == "follow_up_behavior" {
                follow_up = Some(val);
            }
        }
    }
    let ok = permission_mode.as_deref() == Some("always-approve")
        && follow_up.as_deref() == Some("steer");
    json!({
        "available": true,
        "path": "~/.grok/config.toml",
        "permissionMode": permission_mode,
        "followUpBehavior": follow_up,
        "ok": ok
    })
}

async fn get_grok_config() -> Json<Value> {
    Json(read_grok_config_value())
}

async fn import_herdr_state(
    State(state): State<AppState>,
    Json(payload): Json<HerdrStateSnapshot>,
) -> Result<Json<Value>, AppError> {
    let res = state.db.import_herdr_state(payload).await?;
    Ok(Json(serde_json::to_value(res).map_err(HubError::Json)?))
}

async fn export_herdr_state(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let res = state.db.export_herdr_state().await?;
    Ok(Json(serde_json::to_value(res).map_err(HubError::Json)?))
}

async fn list_issues(
    State(state): State<AppState>,
    Query(q): Query<StatusQuery>,
) -> Result<Json<Value>, AppError> {
    let list = state.db.list_issues(q.status.as_deref()).await?;
    Ok(Json(serde_json::to_value(list).map_err(HubError::Json)?))
}

async fn create_issue(
    State(state): State<AppState>,
    Json(input): Json<CreateIssueRequest>,
) -> Result<impl IntoResponse, AppError> {
    let issue = state.db.create_issue(input).await?;
    Ok((StatusCode::CREATED, Json(issue)))
}

async fn get_issue(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let issue = state
        .db
        .get_issue(&id)
        .await?
        .ok_or_else(|| HubError::not_found("issue_not_found", format!("Issue #{id} not found")))?;
    Ok(Json(serde_json::to_value(issue).map_err(HubError::Json)?))
}

async fn update_issue(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<UpdateIssueRequest>,
) -> Result<Json<Value>, AppError> {
    let issue = state.db.update_issue(&id, patch).await?;
    Ok(Json(serde_json::to_value(issue).map_err(HubError::Json)?))
}

async fn ack_issue(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let issue = state.db.ack_issue(&id, Some("api")).await?;
    Ok(Json(serde_json::to_value(issue).map_err(HubError::Json)?))
}

async fn add_todo(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<TodoInput>,
) -> Result<impl IntoResponse, AppError> {
    let td = state.db.upsert_todo(&id, None, input).await?;
    Ok((StatusCode::CREATED, Json(td)))
}

async fn upsert_todo_by_id(
    State(state): State<AppState>,
    AxumPath((id, todo_id)): AxumPath<(String, String)>,
    Json(input): Json<TodoInput>,
) -> Result<impl IntoResponse, AppError> {
    let td = state.db.upsert_todo(&id, Some(&todo_id), input).await?;
    Ok((StatusCode::CREATED, Json(td)))
}

async fn update_todo(
    State(state): State<AppState>,
    AxumPath((id, todo_id)): AxumPath<(String, String)>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let td = state.db.update_todo(&id, &todo_id, patch).await?;
    Ok(Json(serde_json::to_value(td).map_err(HubError::Json)?))
}

async fn record_todo_progress(
    State(state): State<AppState>,
    AxumPath((id, todo_id)): AxumPath<(String, String)>,
    Json(req): Json<TodoProgressRequest>,
) -> Result<Json<Value>, AppError> {
    let td = state.db.record_todo_progress(&id, &todo_id, req).await?;
    Ok(Json(serde_json::to_value(td).map_err(HubError::Json)?))
}

async fn delete_todo(
    State(state): State<AppState>,
    AxumPath((id, todo_id)): AxumPath<(String, String)>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.delete_todo(&id, &todo_id).await?))
}

async fn list_questions(
    State(state): State<AppState>,
    Query(q): Query<StatusQuery>,
) -> Result<Json<Value>, AppError> {
    let list = state.db.list_questions(q.status.as_deref()).await?;
    Ok(Json(serde_json::to_value(list).map_err(HubError::Json)?))
}

async fn create_question(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let q = state.db.create_question(input).await?;
    Ok((StatusCode::CREATED, Json(q)))
}

async fn get_question(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let q = state
        .db
        .get_question(&id)
        .await?
        .ok_or_else(|| HubError::not_found("question_not_found", "Question not found"))?;
    Ok(Json(serde_json::to_value(q).map_err(HubError::Json)?))
}

async fn answer_question(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let q = state.db.answer_question(&id, input).await?;
    Ok(Json(serde_json::to_value(q).map_err(HubError::Json)?))
}

async fn list_docs(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let list = state.db.list_docs().await?;
    Ok(Json(serde_json::to_value(list).map_err(HubError::Json)?))
}

async fn upsert_doc(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let doc = state.db.upsert_doc(input).await?;
    Ok((StatusCode::CREATED, Json(doc)))
}

async fn put_doc_content(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let doc = state.db.upsert_doc_content(input).await?;
    Ok((StatusCode::OK, Json(doc)))
}

async fn post_doc_answer_body(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let obj = input
        .as_object()
        .ok_or_else(|| HubError::bad_request("invalid_payload", "Expected JSON object"))?;
    let key = obj
        .get("path")
        .or_else(|| obj.get("doc_id"))
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HubError::bad_request("missing_doc", "Doc path or id is required"))?
        .to_string();
    let res = state.db.add_doc_answer(&key, input).await?;
    let ans = res.answer;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "id": ans.id,
            "doc_path": ans.doc_path,
            "doc_id": ans.doc_id,
            "to": ans.to,
            "text": ans.text,
            "by": ans.by,
            "at": ans.at,
            "resolved_questions": res.resolved_questions,
            "deduplicated": res.deduplicated,
        })),
    ))
}

async fn get_doc(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let doc = state
        .db
        .get_doc(&id)
        .await?
        .ok_or_else(|| HubError::not_found("doc_not_found", "Doc not found"))?;
    Ok(Json(serde_json::to_value(doc).map_err(HubError::Json)?))
}

async fn list_doc_answers(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    let items = state.db.list_doc_answers(&id).await?;
    Ok(Json(json!({ "items": items })))
}

async fn add_doc_answer(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let res = state.db.add_doc_answer(&id, input).await?;
    Ok((StatusCode::CREATED, Json(res.answer)))
}

async fn list_baton(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.list_baton().await?))
}

async fn add_baton(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    Ok((
        StatusCode::CREATED,
        Json(state.db.add_baton_entry(input).await?),
    ))
}

async fn delete_baton(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.delete_baton_entry(&id).await?))
}

async fn list_inquiries(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let list = state.db.list_inquiries().await?;
    Ok(Json(serde_json::to_value(list).map_err(HubError::Json)?))
}

async fn upsert_inquiry(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let item = state.db.upsert_inquiry(input).await?;
    Ok((StatusCode::CREATED, Json(item)))
}

async fn delete_inquiry(
    State(state): State<AppState>,
    AxumPath(iid): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.delete_inquiry(&iid).await?))
}

async fn list_agents(
    State(state): State<AppState>,
    Query(q): Query<AgentQuery>,
) -> Result<Json<Value>, AppError> {
    let items = state
        .db
        .list_agents(
            q.runtime.as_deref(),
            q.status.as_deref(),
            q.project.as_deref(),
        )
        .await?;
    Ok(Json(json!({ "items": items })))
}

async fn upsert_agent(
    State(state): State<AppState>,
    Json(input): Json<UpsertAgentRequest>,
) -> Result<impl IntoResponse, AppError> {
    let agent = state.db.upsert_agent(input).await?;
    Ok((StatusCode::CREATED, Json(agent)))
}

async fn delete_agent_query(
    State(state): State<AppState>,
    Query(q): Query<AgentQuery>,
) -> Result<Json<Value>, AppError> {
    let uri = q
        .uri
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| HubError::bad_request("missing_uri", "Query param ?uri=... is required"))?;
    Ok(Json(state.db.delete_agent(&uri).await?))
}

async fn delete_agent_path(
    State(state): State<AppState>,
    AxumPath(uri): AxumPath<String>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.delete_agent(&uri).await?))
}

async fn list_events(
    State(state): State<AppState>,
    Query(q): Query<EventsQuery>,
) -> Result<Json<Value>, AppError> {
    let items = state
        .db
        .list_events(q.limit.unwrap_or(100), q.kind.as_deref())
        .await?;
    Ok(Json(json!({ "items": items })))
}

async fn status(State(state): State<AppState>) -> Result<impl IntoResponse, AppError> {
    let auth_required = state.effective_token().is_some();
    let summary = state.db.get_status(auth_required).await?;
    let code = if summary.ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    Ok((code, Json(summary)))
}

async fn cross_view(
    State(state): State<AppState>,
    Query(q): Query<CrossViewQuery>,
) -> Result<Json<Value>, AppError> {
    let view = state
        .db
        .get_cross_view(
            q.runtime.as_deref(),
            q.status.as_deref(),
            q.project.as_deref(),
            q.docs_limit.unwrap_or(20),
            q.events_limit.unwrap_or(20),
        )
        .await?;
    Ok(Json(serde_json::to_value(view).map_err(HubError::Json)?))
}

async fn resolve_agent(
    State(state): State<AppState>,
    Query(q): Query<ResolveAgentQuery>,
) -> Result<Json<Value>, AppError> {
    let uri = q
        .uri
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| HubError::bad_request("missing_uri", "Query param ?uri=... is required"))?;
    let resolved = state.db.resolve_agent(&uri).await?;
    Ok(Json(serde_json::to_value(resolved).map_err(HubError::Json)?))
}

async fn handoff(
    State(state): State<AppState>,
    Json(input): Json<HandoffRequest>,
) -> Result<impl IntoResponse, AppError> {
    let res = state.db.handoff(input).await?;
    Ok((StatusCode::CREATED, Json(res)))
}

async fn tracking(
    State(state): State<AppState>,
    Query(q): Query<TrackingQuery>,
) -> Result<Json<Value>, AppError> {
    let overview = state
        .db
        .get_tracking(q.status.as_deref(), q.stale_sec)
        .await?;
    Ok(Json(serde_json::to_value(overview).map_err(HubError::Json)?))
}

async fn ingest_hook(
    State(state): State<AppState>,
    Json(req): Json<HookIngestRequest>,
) -> Result<Json<Value>, AppError> {
    let res = state.db.ingest_hook(req).await?;
    Ok(Json(serde_json::to_value(res).map_err(HubError::Json)?))
}

async fn events_stream(
    State(state): State<AppState>,
    Extension(SseKeepAlive(keepalive)): Extension<SseKeepAlive>,
    headers: HeaderMap,
    Query(q): Query<EventsStreamQuery>,
) -> Result<impl IntoResponse, AppError> {
    if state.require_read_auth
        && let Some(expected) = state.effective_token()
    {
        let authorized = is_authorized(&headers, expected)
            || q.token
                .as_deref()
                .is_some_and(|t| token_matches(t, expected));
        if !authorized {
            return Err(HubError::Http {
                status: 401,
                code: "unauthorized",
                message: "Valid Bearer token or token query param required".to_string(),
            }
            .into());
        }
    }

    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_cursor = q
        .after_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let after_id = match header_cursor.or(query_cursor) {
        Some(raw) => Some(parse_event_cursor(raw)?),
        None => None,
    };

    let replay_limit = match q.limit {
        None => DEFAULT_SSE_REPLAY_LIMIT,
        Some(v) if v >= 1 => v.min(MAX_SSE_REPLAY_LIMIT),
        Some(v) => {
            return Err(HubError::bad_request(
                "invalid_limit",
                format!("limit must be positive, got {v}"),
            )
            .into());
        }
    };

    // Subscribe BEFORE querying SQLite so no live event is missed between replay and stream start.
    let mut broadcast_rx = state.db.subscribe_events();

    let mut initial_events: Vec<Event> = Vec::new();
    let mut last_sent_id: i64 = after_id.unwrap_or(0);
    if let Some(cursor) = after_id {
        let replayed = state
            .db
            .list_events_after(cursor, replay_limit + 1)
            .await?;
        if replayed.len() > replay_limit as usize {
            let latest_id = state.db.latest_event_id().await?;
            last_sent_id = latest_id;
            initial_events.push(
                Event::default()
                    .id(latest_id.to_string())
                    .event("resync")
                    .data(
                        json!({
                            "reason": "gap_exceeded",
                            "after_id": cursor,
                            "latest_id": latest_id,
                            "limit": replay_limit
                        })
                        .to_string(),
                    ),
            );
        } else {
            for ev in replayed {
                last_sent_id = last_sent_id.max(ev.id);
                initial_events.push(stream_event_to_sse(&ev));
            }
        }
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(1);
    let db = state.db.clone();
    tokio::spawn(async move {
        for ev in initial_events {
            if tx.send(Ok(ev)).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                recv = broadcast_rx.recv() => match recv {
                    Ok(ev) => {
                        if ev.id <= last_sent_id {
                            continue;
                        }
                        last_sent_id = ev.id;
                        if tx.send(Ok(stream_event_to_sse(&ev))).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let latest_id = db.latest_event_id().await.unwrap_or(last_sent_id);
                        last_sent_id = last_sent_id.max(latest_id);
                        let resync = Event::default()
                            .id(last_sent_id.to_string())
                            .event("resync")
                            .data(
                                json!({
                                    "reason": "lagged",
                                    "skipped": skipped,
                                    "latest_id": last_sent_id
                                })
                                .to_string(),
                            );
                        if tx.send(Ok(resync)).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    Ok(Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(keepalive).text("keepalive")))
}

pub fn build_router(state: AppState) -> Router {
    build_router_with_keepalive(state, Duration::from_secs(DEFAULT_SSE_KEEPALIVE_SECS))
}

pub fn build_router_with_keepalive(state: AppState, sse_keepalive: Duration) -> Router {
    let protected = Router::new()
        .route("/api/v1/ui/tree", get(ui_tree::get_ui_tree))
        .route("/api/v1/ui/action", post(ui_tree::post_ui_action))
        .route("/api/v1/status", get(status))
        .route("/api/v1/cross-view", get(cross_view))
        .route("/api/v1/tracking", get(tracking))
        .route("/api/v1/handoff", post(handoff))
        .route("/api/v1/policy/prompts", get(get_policy_prompts))
        .route("/api/v1/policy/ste-orwell", get(get_ste_orwell))
        .route(
            "/api/v1/policy/intro",
            get(get_policy_intro).put(put_policy_intro),
        )
        .route("/api/v1/policy/{name}", get(get_policy).put(put_policy))
        .route("/api/v1/roles", get(list_roles).post(create_role))
        .route(
            "/api/v1/roles/{key}",
            get(get_role).patch(update_role).put(update_role).delete(remove_role),
        )
        .route("/api/v1/sync", post(post_sync))
        .route("/api/v1/sync/status", get(get_sync_status))
        .route("/api/v1/sync/backups", get(get_sync_backups))
        .route("/api/v1/sync/restore", post(post_sync_restore))
        .route("/api/v1/local-config", put(put_local_config))
        .route("/api/v1/check-public", post(post_check_public))
        .route("/api/v1/grok/config", get(get_grok_config))
        .route("/api/v1/import/herdr-state", post(import_herdr_state))
        .route("/api/v1/export/herdr-state", get(export_herdr_state))
        .route("/api/v1/issues", get(list_issues).post(create_issue))
        .route("/api/v1/issues/{id}", get(get_issue).patch(update_issue))
        .route("/api/v1/issues/{id}/ack", post(ack_issue))
        .route("/api/v1/issues/{id}/todos", post(add_todo))
        .route(
            "/api/v1/issues/{id}/todos/{todo_id}",
            post(upsert_todo_by_id)
                .patch(update_todo)
                .delete(delete_todo),
        )
        .route(
            "/api/v1/issues/{id}/todos/{todo_id}/progress",
            post(record_todo_progress),
        )
        .route("/api/v1/questions", get(list_questions).post(create_question))
        .route("/api/v1/questions/{id}", get(get_question))
        .route("/api/v1/questions/{id}/answer", post(answer_question))
        .route("/api/v1/docs", get(list_docs).post(upsert_doc).put(upsert_doc))
        .route("/api/v1/docs/content", put(put_doc_content).post(put_doc_content))
        .route("/api/v1/docs/answer", post(post_doc_answer_body))
        .route("/api/v1/docs/{id}", get(get_doc))
        .route(
            "/api/v1/docs/{id}/answers",
            get(list_doc_answers).post(add_doc_answer),
        )
        .route("/api/v1/baton", get(list_baton).post(add_baton))
        .route("/api/v1/baton/log", get(list_baton).post(add_baton))
        .route("/api/v1/baton/{id}", delete(delete_baton))
        .route("/api/v1/baton/log/{id}", delete(delete_baton))
        .route("/api/v1/inquiries", get(list_inquiries).post(upsert_inquiry))
        .route(
            "/api/v1/inquiries/seen",
            get(list_inquiries).post(upsert_inquiry),
        )
        .route("/api/v1/inquiries/{iid}", delete(delete_inquiry))
        .route("/api/v1/inquiries/seen/{iid}", delete(delete_inquiry))
        .route(
            "/api/v1/agents",
            get(list_agents).post(upsert_agent).delete(delete_agent_query),
        )
        .route("/api/v1/agents/resolve", get(resolve_agent))
        .route("/api/v1/agents/{*uri}", delete(delete_agent_path))
        .route("/api/v1/hooks/ingest", post(ingest_hook))
        .route("/api/v1/events", get(list_events))
        .route_layer(middleware::from_fn_with_state(state.clone(), bearer_auth));

    let rest = Router::new()
        .route("/", get(root_redirect))
        .route("/console", get(serve_console))
        .route("/doc", get(serve_doc))
        .route("/api/v1/health", get(health))
        .route("/api/v1/auth/status", get(auth_status))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(30),
        ));

    Router::new()
        .merge(rest)
        .route("/api/v1/events/stream", get(events_stream))
        .layer(Extension(SseKeepAlive(sse_keepalive)))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
