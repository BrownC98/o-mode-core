use std::path::PathBuf;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use omode_common::{
    CreateIssueRequest, HandoffRequest, HerdrStateSnapshot, TodoInput, UpdateIssueRequest,
    UpsertAgentRequest,
};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::db::{HubDb, HubError};

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub db: HubDb,
    pub data_dir: String,
    pub token: Option<String>,
    pub policy_dir: PathBuf,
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

fn is_authorized(headers: &HeaderMap, expected: &str) -> bool {
    let expected_bytes = expected.as_bytes();
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(token) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
    {
        let provided = token.trim().as_bytes();
        if provided.len() == expected_bytes.len() && bool::from(provided.ct_eq(expected_bytes)) {
            return true;
        }
    }
    if let Some(token) = headers.get("x-omode-token").and_then(|v| v.to_str().ok()) {
        let provided = token.trim().as_bytes();
        if provided.len() == expected_bytes.len() && bool::from(provided.ct_eq(expected_bytes)) {
            return true;
        }
    }
    false
}

async fn bearer_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, Response> {
    if let Some(ref expected) = state.token
        && !expected.is_empty()
        && !is_authorized(req.headers(), expected)
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized", "message": "Valid Bearer token required" })),
        )
            .into_response());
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

async fn health(State(state): State<AppState>) -> Result<impl IntoResponse, AppError> {
    let auth_required = state.token.as_deref().is_some_and(|t| !t.is_empty());
    let h = state.db.get_health(&state.data_dir, auth_required).await?;
    let status = if h.ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    Ok((status, Json(h)))
}

async fn get_policy(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, AppError> {
    if !matches!(name.as_str(), "roles" | "baton" | "programs") {
        return Err(HubError::not_found("policy_not_found", format!("Policy {name} not found")).into());
    }
    let file_path = state.policy_dir.join(format!("{name}.json"));
    let raw = tokio::fs::read_to_string(&file_path)
        .await
        .map_err(|_| HubError::not_found("policy_not_found", format!("Policy {name} not found")))?;
    let val: Value = serde_json::from_str(&raw).map_err(HubError::Json)?;
    Ok(Json(val))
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
    Path(id): Path<String>,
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
    Path(id): Path<String>,
    Json(patch): Json<UpdateIssueRequest>,
) -> Result<Json<Value>, AppError> {
    let issue = state.db.update_issue(&id, patch).await?;
    Ok(Json(serde_json::to_value(issue).map_err(HubError::Json)?))
}

async fn add_todo(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<TodoInput>,
) -> Result<impl IntoResponse, AppError> {
    let td = state.db.upsert_todo(&id, None, input).await?;
    Ok((StatusCode::CREATED, Json(td)))
}

async fn upsert_todo_by_id(
    State(state): State<AppState>,
    Path((id, todo_id)): Path<(String, String)>,
    Json(input): Json<TodoInput>,
) -> Result<impl IntoResponse, AppError> {
    let td = state.db.upsert_todo(&id, Some(&todo_id), input).await?;
    Ok((StatusCode::CREATED, Json(td)))
}

async fn update_todo(
    State(state): State<AppState>,
    Path((id, todo_id)): Path<(String, String)>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let td = state.db.update_todo(&id, &todo_id, patch).await?;
    Ok(Json(serde_json::to_value(td).map_err(HubError::Json)?))
}

async fn delete_todo(
    State(state): State<AppState>,
    Path((id, todo_id)): Path<(String, String)>,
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
    Path(id): Path<String>,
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
    Path(id): Path<String>,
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

async fn get_doc(
    State(state): State<AppState>,
    Path(id): Path<String>,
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
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let items = state.db.list_doc_answers(&id).await?;
    Ok(Json(json!({ "items": items })))
}

async fn add_doc_answer(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    let ans = state.db.add_doc_answer(&id, input).await?;
    Ok((StatusCode::CREATED, Json(ans)))
}

async fn list_baton(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    Ok(Json(state.db.list_baton().await?))
}

async fn add_baton(
    State(state): State<AppState>,
    Json(input): Json<Value>,
) -> Result<impl IntoResponse, AppError> {
    Ok((StatusCode::CREATED, Json(state.db.add_baton_entry(input).await?)))
}

async fn delete_baton(
    State(state): State<AppState>,
    Path(id): Path<String>,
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
    Path(iid): Path<String>,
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
    Path(uri): Path<String>,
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
    let auth_required = state.token.as_deref().is_some_and(|t| !t.is_empty());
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

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/cross-view", get(cross_view))
        .route("/api/v1/handoff", post(handoff))
        .route("/api/v1/policy/{name}", get(get_policy))
        .route("/api/v1/import/herdr-state", post(import_herdr_state))
        .route("/api/v1/export/herdr-state", get(export_herdr_state))
        .route("/api/v1/issues", get(list_issues).post(create_issue))
        .route("/api/v1/issues/{id}", get(get_issue).patch(update_issue))
        .route("/api/v1/issues/{id}/todos", post(add_todo))
        .route(
            "/api/v1/issues/{id}/todos/{todo_id}",
            post(upsert_todo_by_id)
                .patch(update_todo)
                .delete(delete_todo),
        )
        .route("/api/v1/questions", get(list_questions).post(create_question))
        .route("/api/v1/questions/{id}", get(get_question))
        .route("/api/v1/questions/{id}/answer", post(answer_question))
        .route("/api/v1/docs", get(list_docs).post(upsert_doc))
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
        .route("/api/v1/events", get(list_events))
        .route_layer(middleware::from_fn_with_state(state.clone(), bearer_auth));

    Router::new()
        .route("/api/v1/health", get(health))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(30),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
