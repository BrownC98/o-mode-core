use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use omode_hub::{AppState, HubDb, build_router, build_router_with_keepalive};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_stream::StreamExt;
use tower::ServiceExt;

fn repo_policy_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("policy")
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn hub_api_full_crud_wal_and_events() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("omode-hub.db");
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    // Health
    let (st, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["ok"], true);
    assert_eq!(health["db"], "ok");
    assert_eq!(health["journal_mode"], "wal");
    assert_eq!(health["foreign_keys"], true);
    assert_eq!(health["schema_version"], 4);

    // Policy endpoint
    let (st, roles) = send_json(&app, Method::GET, "/api/v1/policy/roles", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(roles["roles"].as_array().unwrap().len() >= 8);

    // Issues & TODOs + auto-close settle
    let (st, issue) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({ "title": "Rust Hub CRUD", "by": "t101" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(issue["id"], 1);

    let (st, td1) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/1/todos",
        None,
        Some(json!({ "text": "First todo", "agent": "wsl/t2" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(td1["n"], 1);

    let (st, td2) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/1/todos/2",
        None,
        Some(json!({ "text": "Second todo", "agent": "wsl/t2" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(td2["n"], 2);

    let (st, _) = send_json(
        &app,
        Method::PATCH,
        "/api/v1/issues/1/todos/1",
        None,
        Some(json!({ "state": "done" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, patched) = send_json(
        &app,
        Method::PATCH,
        "/api/v1/issues/1",
        None,
        Some(json!({ "title": "Rust Hub CRUD (Renamed)" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(patched["title"], "Rust Hub CRUD (Renamed)");

    let (st, _) = send_json(&app, Method::DELETE, "/api/v1/issues/1/todos/2", None, None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, after) = send_json(&app, Method::GET, "/api/v1/issues/1", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(after["status"], "closed");
    assert_eq!(after["todos"].as_array().unwrap().len(), 1);

    // Questions
    let (st, q) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        None,
        Some(json!({ "from": "wsl/t2", "text": "Deploy now?", "opts": ["Yes", "No"], "rec": 1, "issue": 1, "todo": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(q["status"], "open");
    let qid = q["id"].as_i64().unwrap();

    let (st, ans) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/questions/{qid}/answer"),
        None,
        Some(json!({ "choice": 1, "label": "Yes", "by": "user" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ans["status"], "answered");
    assert_eq!(ans["answer"]["choice"], 1);

    // Re-answering without force returns 409
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/questions/{qid}/answer"),
        None,
        Some(json!({ "choice": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Docs & Doc Answers
    let (st, doc) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        None,
        Some(json!({ "path": "docs/RPT-001.html", "id": "RPT-001", "kind": "progress", "title": "Stage 2 Report", "owner": "t101" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(doc["id"], "RPT-001");

    let (st, dans) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/RPT-001/answers",
        None,
        Some(json!({ "to": "t101", "text": "Looks good", "by": "user" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(dans["text"], "Looks good");

    let (st, doc_detail) = send_json(&app, Method::GET, "/api/v1/docs/RPT-001", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(doc_detail["answers"].as_array().unwrap().len(), 1);
    assert_eq!(doc_detail["lastAnswer"]["text"], "Looks good");

    // Baton Log
    let (st, baton) = send_json(
        &app,
        Method::POST,
        "/api/v1/baton/log",
        None,
        Some(json!({ "from": "t1", "to": "t2", "kind": "claude", "model": "gemini-4-neon", "effort": "high", "reason": "limit" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let bid = baton["id"].as_i64().unwrap();
    let (st, list) = send_json(&app, Method::GET, "/api/v1/baton/log", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["log"].as_array().unwrap().len(), 1);
    let (st, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/baton/log/{bid}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Inquiries Seen
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/inquiries",
        None,
        Some(json!({ "iid": "501", "status": "dispatched", "oIssue": 1, "title": "[Inquiry] Test" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, inq_list) = send_json(&app, Method::GET, "/api/v1/inquiries", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(inq_list["items"].as_array().unwrap().len(), 1);
    let (st, _) = send_json(&app, Method::DELETE, "/api/v1/inquiries/501", None, None).await;
    assert_eq!(st, StatusCode::OK);

    // Runtime Agents
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({ "uri": "herdr://t101", "role": "root", "program": "grok", "status": "active" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({ "uri": "paseo://wsl/a1", "role": "worker-mid", "program": "codex", "status": "idle" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, bad) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({ "uri": "invalid://x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"], "invalid_runtime_uri");

    let (st, agents) = send_json(&app, Method::GET, "/api/v1/agents?runtime=herdr", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(agents["items"].as_array().unwrap().len(), 1);

    let (st, _) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/agents?uri=paseo%3A%2F%2Fwsl%2Fa1",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Events
    let (st, events) = send_json(&app, Method::GET, "/api/v1/events?limit=50", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(events["items"].as_array().unwrap().len() >= 10);
}

#[tokio::test]
async fn hub_api_bearer_token_auth_keeps_health_open() {
    let db = HubDb::connect(":memory:").await.unwrap();
    let app = build_router(
        AppState::new(
            db,
            "/tmp",
            Some("test-hub-secret".into()),
            repo_policy_dir(),
        )
        .with_require_read_auth(true),
    );

    // Health stays open without token
    let (st, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["authRequired"], true);

    // Protected route rejects missing or wrong token
    let (st, _) = send_json(&app, Method::GET, "/api/v1/issues", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = send_json(&app, Method::GET, "/api/v1/issues", Some("wrong"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Correct Bearer token succeeds
    let (st, issues) = send_json(
        &app,
        Method::GET,
        "/api/v1/issues",
        Some("test-hub-secret"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(issues["items"].as_array().unwrap().len(), 0);

    // Stage 3 + Tracking routes also require Bearer token
    for (method, path, body) in [
        (Method::GET, "/api/v1/status", None),
        (Method::GET, "/api/v1/cross-view", None),
        (Method::GET, "/api/v1/tracking", None),
        (Method::GET, "/api/v1/agents/resolve?uri=herdr%3A%2F%2Ft1", None),
        (
            Method::POST,
            "/api/v1/handoff",
            Some(json!({ "from_uri": "herdr://t1", "to_uri": "paseo://wsl/a1" })),
        ),
    ] {
        let (st, _) = send_json(&app, method.clone(), path, None, body.clone()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "expected 401 for {path}");
        let (st_ok, _) = send_json(&app, method, path, Some("test-hub-secret"), body).await;
        assert!(st_ok.is_success(), "expected 2xx with token for {path}, got {st_ok}");
    }
}

#[tokio::test]
async fn hub_api_stage3_status_cross_view_resolve_and_handoff() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect(tmp.path().join("stage3.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    // Register agents across all 4 URI schemes (including uppercase scheme canonicalization)
    for payload in [
        json!({
            "uri": "HERDR://wsl/t12",
            "role": "lead",
            "program": "grok",
            "model": "gemini-4-neon",
            "effort": "high",
            "status": "active",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "paseo://wsl/a1",
            "role": "worker-mid",
            "program": "codex",
            "status": "active",
            "parent_uri": "herdr://wsl/t12",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "paseo://win/a2",
            "role": "worker-easy",
            "program": "omp",
            "status": "idle",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "loom://node-1/n7",
            "role": "planner",
            "program": "grok",
            "status": "active"
        }),
        json!({
            "uri": "orca://ws/wt-1",
            "role": "reviewer",
            "program": "codex",
            "status": "active"
        }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", None, Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Create issues, todos (including legacy bare Herdr address + cross-runtime URIs), questions, docs
    let (st, i1) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({ "title": "Cross-runtime stage 3", "by": "herdr://wsl/t12" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid1 = i1["id"].as_i64().unwrap();

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid1}/todos"),
        None,
        Some(json!({ "text": "Legacy Herdr task", "agent": "wsl/t12", "state": "doing" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid1}/todos"),
        None,
        Some(json!({ "text": "Paseo adapter task", "agent": "paseo://wsl/a1", "state": "todo" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, i2) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({ "title": "Orca review", "by": "orca://ws/wt-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid2 = i2["id"].as_i64().unwrap();
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid2}/todos"),
        None,
        Some(json!({ "text": "Review PR", "agent": "orca://ws/wt-1", "state": "doing" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Open questions
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        None,
        Some(json!({ "from": "paseo://wsl/a1", "text": "Ship URI helpers?", "issue": iid1, "todo": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        None,
        Some(json!({ "from": "wsl/t12", "text": "Legacy question?", "issue": iid1, "todo": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // One open doc + one approved doc
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        None,
        Some(json!({ "path": "docs/DEC-004.html", "id": "DEC-004", "kind": "decision", "state": "approved", "owner": "herdr://wsl/t12" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        None,
        Some(json!({ "path": "docs/MOCK-003.html", "id": "MOCK-003", "kind": "mockup", "state": "open", "owner": "paseo://wsl/a1" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. GET /api/v1/status
    let (st, status_val) = send_json(&app, Method::GET, "/api/v1/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_val["ok"], true);
    assert_eq!(status_val["journal_mode"], "wal");
    assert_eq!(status_val["open"]["issues"], 2);
    assert_eq!(status_val["open"]["todos"], 3);
    assert_eq!(status_val["open"]["questions"], 2);
    assert_eq!(status_val["open"]["docs"], 1);
    assert_eq!(status_val["runtimes"]["herdr"]["total"], 1);
    assert_eq!(status_val["runtimes"]["herdr"]["active"], 1);
    assert_eq!(status_val["runtimes"]["paseo"]["total"], 2);
    assert_eq!(status_val["runtimes"]["paseo"]["active"], 1);
    assert_eq!(status_val["runtimes"]["loom"]["total"], 1);
    assert_eq!(status_val["runtimes"]["loom"]["active"], 1);
    assert_eq!(status_val["runtimes"]["orca"]["total"], 1);
    assert_eq!(status_val["runtimes"]["orca"]["active"], 1);

    // 2. GET /api/v1/cross-view (unfiltered + filtered + invalid)
    let (st, cv_all) = send_json(&app, Method::GET, "/api/v1/cross-view", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cv_all["agents_by_runtime"]["herdr"].as_array().unwrap().len(), 1);
    assert_eq!(cv_all["agents_by_runtime"]["paseo"].as_array().unwrap().len(), 2);
    assert_eq!(cv_all["agents_by_runtime"]["loom"].as_array().unwrap().len(), 1);
    assert_eq!(cv_all["agents_by_runtime"]["orca"].as_array().unwrap().len(), 1);
    assert_eq!(cv_all["open_issues"].as_array().unwrap().len(), 2);
    assert_eq!(cv_all["open_questions"].as_array().unwrap().len(), 2);
    assert_eq!(cv_all["recent_docs"].as_array().unwrap().len(), 2);
    assert!(!cv_all["recent_events"].as_array().unwrap().is_empty());

    let (st, cv_paseo) =
        send_json(&app, Method::GET, "/api/v1/cross-view?runtime=paseo", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cv_paseo["runtime"], "paseo");
    assert_eq!(cv_paseo["agents_by_runtime"].as_object().unwrap().len(), 1);
    assert_eq!(cv_paseo["agents_by_runtime"]["paseo"].as_array().unwrap().len(), 2);
    assert_eq!(cv_paseo["open_issues"].as_array().unwrap().len(), 1);
    assert_eq!(cv_paseo["open_issues"][0]["id"], iid1);
    assert_eq!(cv_paseo["recent_docs"].as_array().unwrap().len(), 1);
    assert_eq!(cv_paseo["recent_docs"][0]["id"], "MOCK-003");

    let (st, cv_bad) =
        send_json(&app, Method::GET, "/api/v1/cross-view?runtime=unknown", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(cv_bad["error"], "invalid_runtime");

    // 3. GET /api/v1/agents/resolve
    let (st, res_herdr) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents/resolve?uri=herdr%3A%2F%2Fwsl%2Ft12",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res_herdr["registered"], true);
    assert_eq!(res_herdr["parsed"]["runtime"], "herdr");
    assert_eq!(res_herdr["parsed"]["scope"], "wsl");
    assert_eq!(res_herdr["parsed"]["target"], "t12");
    assert_eq!(res_herdr["agent"]["model"], "gemini-4-neon");
    assert_eq!(res_herdr["assigned_todos"].as_array().unwrap().len(), 1);
    assert_eq!(res_herdr["open_questions"].as_array().unwrap().len(), 1);

    let (st, res_unreg) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents/resolve?uri=loom%3A%2F%2Fn99",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res_unreg["registered"], false);
    assert!(res_unreg["agent"].is_null());

    let (st, res_missing) =
        send_json(&app, Method::GET, "/api/v1/agents/resolve", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(res_missing["error"], "missing_uri");

    let (st, res_invalid) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents/resolve?uri=http%3A%2F%2Fexample.com",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(res_invalid["error"], "invalid_runtime_uri");

    // 4. POST /api/v1/handoff (cross-runtime with todo reassignment)
    let (st, ho) = send_json(
        &app,
        Method::POST,
        "/api/v1/handoff",
        None,
        Some(json!({
            "from_uri": "paseo://wsl/a1",
            "to_uri": "orca://ws/wt-1",
            "issue_id": iid1,
            "todo_id": 2,
            "note": "Move implementation to Orca worktree"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(ho["ok"], true);
    assert_eq!(ho["cross_runtime"], true);
    assert_eq!(ho["todo_reassigned"], true);
    assert_eq!(ho["todo"]["agent"], "orca://ws/wt-1");
    assert_eq!(ho["todo"]["from"], "paseo://wsl/a1");
    assert_eq!(ho["note"], "Move implementation to Orca worktree");

    // Verify reassigned todo now resolves under orca://ws/wt-1 (2 todos across 2 issues)
    let (st, res_orca) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents/resolve?uri=orca%3A%2F%2Fws%2Fwt-1",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res_orca["assigned_todos"].as_array().unwrap().len(), 2);

    // Verify agent.handoff event recorded in events table
    let (st, ho_events) =
        send_json(&app, Method::GET, "/api/v1/events?kind=agent.handoff", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ho_events["items"].as_array().unwrap().len(), 1);
    assert_eq!(ho_events["items"][0]["actor"], "paseo://wsl/a1");
    assert_eq!(ho_events["items"][0]["payload"]["to_uri"], "orca://ws/wt-1");

    // Handoff error validations
    let (st, bad_ho) = send_json(
        &app,
        Method::POST,
        "/api/v1/handoff",
        None,
        Some(json!({ "from_uri": "bad://x", "to_uri": "orca://ws/wt-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad_ho["error"], "invalid_runtime_uri");

    let (st, missing_issue) = send_json(
        &app,
        Method::POST,
        "/api/v1/handoff",
        None,
        Some(json!({ "from_uri": "herdr://wsl/t12", "to_uri": "loom://node-1/n7", "todo_id": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(missing_issue["error"], "invalid_handoff_target");

    let (st, missing_todo) = send_json(
        &app,
        Method::POST,
        "/api/v1/handoff",
        None,
        Some(json!({ "from_uri": "herdr://wsl/t12", "to_uri": "loom://node-1/n7", "issue_id": iid1, "todo_id": 99 })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(missing_todo["error"], "todo_not_found");
}

#[tokio::test]
async fn hub_api_concurrent_wal_writes_and_cors_hardening() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("concurrent.db");
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        dir.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    // P0 regression: 16 concurrent POST /api/v1/issues must ALL succeed with BEGIN IMMEDIATE (0 SQLITE_BUSY)
    let mut handles = Vec::new();
    for i in 0..16 {
        let app_clone = app.clone();
        handles.push(tokio::spawn(async move {
            send_json(
                &app_clone,
                Method::POST,
                "/api/v1/issues",
                None,
                Some(json!({ "title": format!("Concurrent issue {i}"), "by": "worker" })),
            )
            .await
        }));
    }
    let mut ids = std::collections::HashSet::new();
    for h in handles {
        let (st, body) = h.await.unwrap();
        assert_eq!(st, StatusCode::CREATED, "unexpected status: {body}");
        ids.insert(body["id"].as_i64().unwrap());
    }
    assert_eq!(ids.len(), 16);

    // P1-1 regression: cross-origin preflight must NOT receive access-control-allow-origin
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/v1/export/herdr-state")
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert!(
        resp.headers().get("access-control-allow-origin").is_none(),
        "permissive CORS must not be enabled"
    );

    // P2-2 regressions: partial agent upsert preserves fields; update_todo clears null & rejects invalid state
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({ "uri": "herdr://t99", "role": "reviewer", "program": "grok", "status": "active" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, ag) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({ "uri": "herdr://t99", "status": "idle" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(ag["role"], "reviewer");
    assert_eq!(ag["program"], "grok");
    assert_eq!(ag["status"], "idle");

    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({
            "title": "Auto settle check",
            "todos": [{ "text": "already done", "state": "done", "agent": "t1" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(iss["status"], "closed");

    let (st, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/issues/{}/todos/1", iss["id"].as_i64().unwrap()),
        None,
        Some(json!({ "state": "bogus_state" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, cleared) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/issues/{}/todos/1", iss["id"].as_i64().unwrap()),
        None,
        Some(json!({ "agent": null, "customMeta": "keep" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cleared.get("agent").is_none());
    assert_eq!(cleared["customMeta"], "keep");
}

#[tokio::test]
async fn hub_api_cross_view_and_agents_filters_and_concurrent_wal_writes() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect(tmp.path().join("filters.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    for payload in [
        json!({
            "uri": "herdr://wsl/t1",
            "role": "lead",
            "status": "active",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "paseo://wsl/a1",
            "role": "worker-mid",
            "status": "active",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "paseo://wsl/a2",
            "role": "worker-easy",
            "status": "idle",
            "project": "o-mode-core"
        }),
        json!({
            "uri": "paseo://win/a3",
            "role": "worker-mid",
            "status": "active",
            "project": "other-proj"
        }),
        json!({
            "uri": "orca://ws/wt-1",
            "role": "reviewer",
            "status": "idle",
            "project": "other-proj"
        }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", None, Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Empty query params (?runtime=&status=&project=) act as unset
    let (st, cv_empty) = send_json(
        &app,
        Method::GET,
        "/api/v1/cross-view?runtime=&status=&project=",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cv_empty.get("runtime").is_none());
    assert_eq!(cv_empty["agents_by_runtime"]["herdr"].as_array().unwrap().len(), 1);
    assert_eq!(cv_empty["agents_by_runtime"]["paseo"].as_array().unwrap().len(), 3);
    assert_eq!(cv_empty["agents_by_runtime"]["orca"].as_array().unwrap().len(), 1);

    // Combined runtime + status + project filtering (case-insensitive runtime & status)
    let (st, cv_combo) = send_json(
        &app,
        Method::GET,
        "/api/v1/cross-view?runtime=PASEO&status=ACTIVE&project=o-mode-core",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cv_combo["runtime"], "paseo");
    assert_eq!(cv_combo["agents_by_runtime"].as_object().unwrap().len(), 1);
    let paseo_items = cv_combo["agents_by_runtime"]["paseo"].as_array().unwrap();
    assert_eq!(paseo_items.len(), 1);
    assert_eq!(paseo_items[0]["uri"], "paseo://wsl/a1");

    // Status-only filtering across all runtimes
    let (st, cv_idle) =
        send_json(&app, Method::GET, "/api/v1/cross-view?status=idle", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cv_idle["agents_by_runtime"]["herdr"].as_array().unwrap().len(), 0);
    assert_eq!(cv_idle["agents_by_runtime"]["paseo"].as_array().unwrap().len(), 1);
    assert_eq!(cv_idle["agents_by_runtime"]["paseo"][0]["uri"], "paseo://wsl/a2");
    assert_eq!(cv_idle["agents_by_runtime"]["orca"].as_array().unwrap().len(), 1);
    assert_eq!(cv_idle["agents_by_runtime"]["orca"][0]["uri"], "orca://ws/wt-1");

    // Project-only filtering across all runtimes
    let (st, cv_proj) = send_json(
        &app,
        Method::GET,
        "/api/v1/cross-view?project=other-proj",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cv_proj["agents_by_runtime"]["herdr"].as_array().unwrap().len(), 0);
    assert_eq!(cv_proj["agents_by_runtime"]["paseo"].as_array().unwrap().len(), 1);
    assert_eq!(cv_proj["agents_by_runtime"]["paseo"][0]["uri"], "paseo://win/a3");
    assert_eq!(cv_proj["agents_by_runtime"]["orca"].as_array().unwrap().len(), 1);

    // Case-insensitive runtime + status + project filtering on GET /api/v1/agents
    let (st, ag_upper) =
        send_json(&app, Method::GET, "/api/v1/agents?runtime=PASEO", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ag_upper["items"].as_array().unwrap().len(), 3);

    let (st, ag_mixed) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents?runtime=Herdr&status=ACTIVE&project=o-mode-core",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mixed_items = ag_mixed["items"].as_array().unwrap();
    assert_eq!(mixed_items.len(), 1);
    assert_eq!(mixed_items[0]["uri"], "herdr://wsl/t1");

    let (st, ag_proj) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents?project=other-proj",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ag_proj["items"].as_array().unwrap().len(), 2);

    let (st, ag_empty) = send_json(
        &app,
        Method::GET,
        "/api/v1/agents?runtime=&status=&project=",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ag_empty["items"].as_array().unwrap().len(), 5);

    let (st, ag_bad) =
        send_json(&app, Method::GET, "/api/v1/agents?runtime=unknown", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(ag_bad["error"], "invalid_runtime");

    // Concurrent WAL write transactions respect busy_timeout via BEGIN IMMEDIATE
    let mut handles = Vec::new();
    for idx in 0..16 {
        let app_clone = app.clone();
        handles.push(tokio::spawn(async move {
            send_json(
                &app_clone,
                Method::POST,
                "/api/v1/issues",
                None,
                Some(json!({ "title": format!("Concurrent issue {idx}"), "by": "herdr://wsl/t1" })),
            )
            .await
        }));
    }
    for handle in handles {
        let (st, body) = handle.await.unwrap();
        assert_eq!(st, StatusCode::CREATED, "concurrent write failed: {body}");
    }
    let (st, issues) = send_json(&app, Method::GET, "/api/v1/issues", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(issues["items"].as_array().unwrap().len(), 16);
}

#[tokio::test]
async fn hub_api_migration_v1_to_v2_preserves_existing_todos_and_extra_tracking() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("legacy-v1.db");

    // Seed a pure v1 schema database with pre-existing rows (including extra_json tracking data)
    {
        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        let v1_sql = include_str!("../migrations/0001_initial.sql");
        sqlx::raw_sql(v1_sql).execute(&pool).await.unwrap();
        // Record migration 1 in _sqlx_migrations the same way sqlx does? No—better:
        // just run v1 statements and verify IF NOT EXISTS in 0001 + ALTER TABLE in 0002 succeed cleanly!
        sqlx::query(
            "INSERT INTO issues (id, title, status, by_agent, created_at, updated_at)
             VALUES (10, 'Legacy v1 issue', 'open', 'herdr://t101', '2026-12-08T00:00:00.000Z', '2026-12-08T00:00:00.000Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO todos (issue_id, n, text, agent, state, updated_at, extra_json)
             VALUES (10, 1, 'Existing todo', 'herdr://wsl/t2', 'doing', '2026-12-08T00:00:00.000Z', ?)",
        )
        .bind(
            json!({
                "phase": "implement",
                "progress_note": "From legacy extra_json",
                "liveness": "active",
                "customFlag": true
            })
            .to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    // Reconnect via HubDb::connect which applies 0002_todo_tracking.sql
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    let (st, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["schema_version"], 4);

    let (st, issue) = send_json(&app, Method::GET, "/api/v1/issues/10", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(issue["title"], "Legacy v1 issue");
    let td = &issue["todos"][0];
    assert_eq!(td["text"], "Existing todo");
    assert_eq!(td["phase"], "implement");
    assert_eq!(td["progress_note"], "From legacy extra_json");
    assert_eq!(td["liveness"], "active");
    assert_eq!(td["customFlag"], true);
}

#[tokio::test]
async fn hub_api_todo_progress_and_tracking_reconciliation() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect(tmp.path().join("tracking.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_policy_dir(),
    ));

    // Register runtime agents:
    // - root (active, excluded from untracked_agents)
    // - wsl/t1 (active, assigned to fresh doing todo)
    // - wsl/t2 (active, assigned to stale doing todo)
    // - wsl/t3 (idle, assigned to doing todo -> unreported_idle)
    // - wsl/t4 (active, NO doing/ask todos -> untracked_agents)
    // - paseo://wsl/a1 (active, assigned to ask todo -> NOT untracked)
    // - wsl/t5 (idle, NO todos -> NOT untracked because not active)
    for payload in [
        json!({ "uri": "herdr://t101", "role": "root", "status": "active" }),
        json!({ "uri": "herdr://wsl/t1", "role": "worker-mid", "status": "active" }),
        json!({ "uri": "herdr://wsl/t2", "role": "worker-mid", "status": "active" }),
        json!({ "uri": "herdr://wsl/t3", "role": "worker-mid", "status": "idle" }),
        json!({ "uri": "herdr://wsl/t4", "role": "worker-high", "status": "active" }),
        json!({ "uri": "paseo://wsl/a1", "role": "designer", "status": "active" }),
        json!({ "uri": "herdr://wsl/t5", "role": "worker-easy", "status": "idle" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", None, Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Create Issue #1 (open) with todos across all 3 buckets + reconciliation cases
    let (st, iss1) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({
            "title": "Agent Work Tracking",
            "by": "herdr://t101",
            "todos": [
                {
                    "n": 1,
                    "text": "Fresh active task",
                    "agent": "herdr://wsl/t1",
                    "state": "doing",
                    "phase": "implement",
                    "progress_note": "Writing migrations",
                    "liveness": "active"
                },
                {
                    "n": 2,
                    "text": "Stale active task",
                    "agent": "herdr://wsl/t2",
                    "state": "doing",
                    "phase": "testing",
                    "last_heartbeat": "2020-01-01T00:00:00.000Z"
                },
                {
                    "n": 3,
                    "text": "Idle agent task",
                    "agent": "wsl/t3",
                    "state": "doing"
                },
                {
                    "n": 4,
                    "text": "Missing agent task",
                    "agent": "herdr://wsl/t999",
                    "state": "doing"
                },
                {
                    "n": 5,
                    "text": "Waiting for human approval",
                    "agent": "paseo://wsl/a1",
                    "state": "ask"
                },
                {
                    "n": 6,
                    "text": "Queued backlog task",
                    "state": "todo"
                },
                {
                    "n": 7,
                    "text": "Already shipped task",
                    "agent": "herdr://wsl/t1",
                    "state": "done",
                    "summary": "Shipped initial contract",
                    "evidence": { "branch": "feat/tracking", "commit": "1111aaa", "files_changed": 3 }
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid1 = iss1["id"].as_i64().unwrap();

    // Create Issue #2 (closed) to verify ?status=open vs ?status=all
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({
            "title": "Closed issue",
            "todos": [{ "text": "Done item", "state": "done", "summary": "Finished" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. POST /api/v1/issues/{id}/todos/{n}/progress — steps upsert/toggle + evidence merge + heartbeat refresh
    let (st, p1) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid1}/todos/1/progress"),
        None,
        Some(json!({
            "phase": "testing",
            "progress_note": "Running integration tests (3/4 passed)",
            "steps": [
                { "text": "Schema migration", "done": false },
                { "text": "Playwright E2E", "done": false }
            ],
            "evidence": {
                "branch": "feat/tracking",
                "files_changed": 5
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p1["phase"], "testing");
    assert_eq!(p1["progress_note"], "Running integration tests (3/4 passed)");
    assert_eq!(p1["liveness"], "active");
    assert!(p1["last_heartbeat"].as_str().is_some());
    assert_eq!(p1["steps"].as_array().unwrap().len(), 2);
    assert_eq!(p1["steps"][0]["id"], "s1");
    assert_eq!(p1["steps"][1]["id"], "s2");

    // Toggle s1 by id, toggle s2 by text, and merge commit/tests into evidence without losing branch/files_changed
    let (st, p2) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid1}/todos/1/progress"),
        None,
        Some(json!({
            "steps": [
                { "id": "s1", "done": true },
                { "text": "playwright e2e", "done": true }
            ],
            "evidence": {
                "commit": "668e7c98c",
                "tests": "41/41 PASS",
                "url": "http://127.0.0.1:47720/doc?p=test"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p2["steps"][0]["text"], "Schema migration");
    assert_eq!(p2["steps"][0]["done"], true);
    assert_eq!(p2["steps"][1]["text"], "Playwright E2E");
    assert_eq!(p2["steps"][1]["done"], true);
    assert_eq!(p2["evidence"]["branch"], "feat/tracking");
    assert_eq!(p2["evidence"]["files_changed"], 5);
    assert_eq!(p2["evidence"]["commit"], "668e7c98c");
    assert_eq!(p2["evidence"]["tests"], "41/41 PASS");
    assert_eq!(p2["evidence"]["url"], "http://127.0.0.1:47720/doc?p=test");

    // Invalid liveness rejected with 400
    let (st, bad_liv) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid1}/todos/1/progress"),
        None,
        Some(json!({ "liveness": "zombie" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad_liv["error"], "invalid_liveness");

    // Verify GET /api/v1/cross-view preserves tracking fields
    let (st, cv) = send_json(&app, Method::GET, "/api/v1/cross-view", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let cv_td1 = &cv["open_issues"][0]["todos"][0];
    assert_eq!(cv_td1["phase"], "testing");
    assert_eq!(cv_td1["evidence"]["commit"], "668e7c98c");
    assert_eq!(cv_td1["steps"].as_array().unwrap().len(), 2);

    // 2. GET /api/v1/tracking (default open, stale_sec=300)
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr["status_filter"], "open");
    assert_eq!(tr["stale_sec"], 300);
    assert_eq!(tr["issues"].as_array().unwrap().len(), 1);
    let tr_iss = &tr["issues"][0];
    assert_eq!(tr_iss["working_count"], 5); // 4 doing + 1 ask
    assert_eq!(tr_iss["ask_count"], 1);
    assert_eq!(tr_iss["remaining_count"], 1); // 1 todo
    assert_eq!(tr_iss["done_count"], 1); // 1 done

    // Verify reconciled liveness values on working todos
    let working = tr_iss["working"].as_array().unwrap();
    assert_eq!(working[0]["liveness"], "active"); // todo 1 fresh + active
    assert_eq!(working[1]["liveness"], "stalled"); // todo 2 stale heartbeat + active agent
    assert_eq!(working[2]["liveness"], "unreported_idle"); // todo 3 idle agent
    assert_eq!(working[3]["liveness"], "unreported_idle"); // todo 4 missing agent
    assert_eq!(working[4]["liveness"], "waiting_human"); // todo 5 ask

    // Verify alerts
    let stalled = tr["stalled_todos"].as_array().unwrap();
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0]["todo_n"], 2);
    assert_eq!(stalled[0]["liveness"], "stalled");

    let idle_alerts = tr["unreported_idle_todos"].as_array().unwrap();
    assert_eq!(idle_alerts.len(), 2);
    let idle_ns: Vec<i64> = idle_alerts
        .iter()
        .map(|a| a["todo_n"].as_i64().unwrap())
        .collect();
    assert_eq!(idle_ns, vec![3, 4]);

    // Verify untracked_agents: ONLY herdr://wsl/t4 (active, non-root, zero doing/ask todos)
    let untracked = tr["untracked_agents"].as_array().unwrap();
    assert_eq!(untracked.len(), 1);
    assert_eq!(untracked[0]["uri"], "herdr://wsl/t4");

    // 3. GET /api/v1/tracking?status=all includes closed issue too
    let (st, tr_all) = send_json(&app, Method::GET, "/api/v1/tracking?status=all", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr_all["status_filter"], "all");
    assert_eq!(tr_all["issues"].as_array().unwrap().len(), 2);
    assert_eq!(tr_all["summary"]["open_issues"], 1);

    // Invalid status / stale_sec rejected
    let (st, _) = send_json(&app, Method::GET, "/api/v1/tracking?status=bogus", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=0", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. POST .../progress with state="done" marks completed and auto-closes single-todo issue
    let (st, iss3) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({
            "title": "Auto close via progress",
            "todos": [{ "text": "Finish work", "agent": "herdr://wsl/t1", "state": "doing" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid3 = iss3["id"].as_i64().unwrap();

    let (st, done_td) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid3}/todos/1/progress"),
        None,
        Some(json!({
            "state": "done",
            "summary": "Completed via progress endpoint",
            "evidence": { "commit": "abc9999", "tests": "12/12 PASS" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(done_td["status"], "closed");
    assert_eq!(done_td["state"], "done");
    assert_eq!(done_td["liveness"], "completed");
    assert_eq!(done_td["summary"], "Completed via progress endpoint");
    assert_eq!(done_td["evidence"]["commit"], "abc9999");
}

async fn read_sse_until(
    body: Body,
    predicate: impl Fn(&str) -> bool,
    timeout_ms: u64,
) -> String {
    let mut stream = body.into_data_stream();
    let mut buf = String::new();
    let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);
    loop {
        if predicate(&buf) {
            return buf;
        }
        tokio::select! {
            _ = &mut deadline => break,
            chunk = stream.next() => match chunk {
                Some(Ok(bytes)) => {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                }
                _ => break,
            }
        }
    }
    buf
}

#[tokio::test]
async fn hub_api_sse_events_stream_live_replay_keepalive_resync_and_auth() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect_with_broadcast_capacity(
        tmp.path().join("sse.db").to_str().unwrap(),
        2,
    )
    .await
    .unwrap();
    let app = build_router_with_keepalive(
        AppState::new(
            db,
            tmp.path().display().to_string(),
            Some("sse-secret".into()),
            repo_policy_dir(),
        )
        .with_require_read_auth(true),
        Duration::from_millis(40),
    );

    // 1. Auth checks: missing/wrong rejected, Bearer header and ?token= query param accepted
    let resp_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_unauth.status(), StatusCode::UNAUTHORIZED);

    let resp_bad_tok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_tok.status(), StatusCode::UNAUTHORIZED);

    // Invalid cursor returns 400
    let resp_bad_cursor = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=sse-secret&after_id=notanumber")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_cursor.status(), StatusCode::BAD_REQUEST);

    // 2. Live event delivery + keepalive comment via ?token= query param (EventSource compatible)
    let live_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=sse-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(live_resp.status(), StatusCode::OK);
    let ct = live_resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("text/event-stream"), "unexpected content-type: {ct}");

    let live_body = live_resp.into_body();
    let reader = tokio::spawn(async move {
        read_sse_until(
            live_body,
            |s| s.contains("event: todo.progress") && s.contains(": keepalive"),
            2000,
        )
        .await
    });

    // Give stream task a tick to start, then write issue + todo progress
    tokio::time::sleep(Duration::from_millis(60)).await;
    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some("sse-secret"),
        Some(json!({
            "title": "SSE Live Test",
            "todos": [{ "text": "Stream check", "state": "doing" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid = iss["id"].as_i64().unwrap();

    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        Some("sse-secret"),
        Some(json!({ "phase": "testing", "progress_note": "Checking SSE" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let live_text = reader.await.unwrap();
    assert!(live_text.contains("event: issue.upsert"), "live SSE: {live_text}");
    assert!(live_text.contains("event: todo.progress"), "live SSE: {live_text}");
    assert!(live_text.contains("\"entity_type\":\"todo\""), "live SSE: {live_text}");
    assert!(live_text.contains(&format!("\"entity_id\":\"{iid}/1\"")), "live SSE: {live_text}");
    assert!(live_text.contains("id: 1"), "live SSE: {live_text}");
    assert!(live_text.contains("id: 2"), "live SSE: {live_text}");
    assert!(live_text.contains(": keepalive"), "live SSE missing keepalive: {live_text}");

    // Add a 3rd event so we have ids 1, 2, 3
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some("sse-secret"),
        Some(json!({ "uri": "herdr://wsl/t77", "role": "worker-mid", "status": "active" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 3. Last-Event-ID header replay (Bearer header auth)
    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream")
                .header("authorization", "Bearer sse-secret")
                .header("last-event-id", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    let replay_text = read_sse_until(
        replay_resp.into_body(),
        |s| s.contains("event: agent.upsert"),
        1000,
    )
    .await;
    assert!(!replay_text.contains("event: issue.upsert"), "should not replay id=1: {replay_text}");
    assert!(replay_text.contains("event: todo.progress"), "missing id=2: {replay_text}");
    assert!(replay_text.contains("event: agent.upsert"), "missing id=3: {replay_text}");

    // 4. after_id query param replay
    let after_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=sse-secret&after_id=2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_resp.status(), StatusCode::OK);
    let after_text = read_sse_until(
        after_resp.into_body(),
        |s| s.contains("event: agent.upsert"),
        1000,
    )
    .await;
    assert!(!after_text.contains("event: todo.progress"), "should not replay id=2: {after_text}");
    assert!(after_text.contains("event: agent.upsert"), "missing id=3: {after_text}");

    // 5. Gap exceeded -> event: resync (3 events after 0 with limit=2)
    let gap_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=sse-secret&after_id=0&limit=2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gap_resp.status(), StatusCode::OK);
    let gap_text = read_sse_until(
        gap_resp.into_body(),
        |s| s.contains("event: resync"),
        1000,
    )
    .await;
    assert!(gap_text.contains("event: resync"), "gap SSE: {gap_text}");
    assert!(gap_text.contains("\"reason\":\"gap_exceeded\""), "gap SSE: {gap_text}");

    // 6. Receiver lag -> event: resync (broadcast capacity is 2; fire 5 writes before reading)
    let lag_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream?token=sse-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lag_resp.status(), StatusCode::OK);

    // Send 5 rapid writes without consuming the SSE stream yet (overflows broadcast buffer of 2)
    for i in 0..5 {
        let (st, _) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/issues/{iid}/todos/1/progress"),
            Some("sse-secret"),
            Some(json!({ "progress_note": format!("burst {i}") })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let lag_text = read_sse_until(
        lag_resp.into_body(),
        |s| s.contains("event: resync") && s.contains("\"reason\":\"lagged\""),
        1500,
    )
    .await;
    assert!(
        lag_text.contains("event: resync") && lag_text.contains("\"reason\":\"lagged\""),
        "expected lagged resync event, got: {lag_text}"
    );
}

fn copy_dir_files(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_file() {
            std::fs::copy(&path, dst.join(entry.file_name())).unwrap();
        }
    }
}

#[tokio::test]
async fn hub_api_console_d3_write_only_auth_policy_sync_and_check_public() {
    let tmp = TempDir::new().unwrap();
    let repo_root = tmp.path().join("repo");
    let policy_dir = repo_root.join("policy");
    let roles_dir = repo_root.join("roles");
    let real_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    copy_dir_files(&real_root.join("policy"), &policy_dir);
    copy_dir_files(&real_root.join("roles"), &roles_dir);

    let herdr_dir = tmp.path().join("herdr");
    let herdr_roles_dir = herdr_dir.join("agent").join("roles");
    std::fs::create_dir_all(&herdr_roles_dir).unwrap();
    let backup_dir = tmp.path().join("backups");
    let local_cfg_path = tmp.path().join("local.json");
    let local_cfg = json!({
        "backupDir": backup_dir.to_string_lossy(),
        "targets": {
            "herdr": {
                "enabled": true,
                "rolesDir": herdr_roles_dir.to_string_lossy(),
                "programsJson": herdr_dir.join("programs.json").to_string_lossy(),
                "batonJson": herdr_dir.join("baton.json").to_string_lossy()
            }
        }
    });
    std::fs::write(&local_cfg_path, serde_json::to_string_pretty(&local_cfg).unwrap()).unwrap();

    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = HubDb::connect(data_dir.join("console.db").to_str().unwrap())
        .await
        .unwrap();
    // D3=2 default: OMODE_HUB_TOKEN set, require_read_auth = false
    let app = build_router(
        AppState::new(
            db,
            data_dir.display().to_string(),
            Some("console-write-secret".into()),
            policy_dir.clone(),
        )
        .with_roles_dir(Some(roles_dir.clone()))
        .with_repo_root(Some(repo_root.clone()))
        .with_local_config_path(Some(local_cfg_path.clone())),
    );

    // 1. GET / redirects to /console and GET /console serves embedded HTML without token
    let root_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(root_resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(root_resp.headers().get("location").unwrap(), "/console");

    let console_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(console_resp.status(), StatusCode::OK);
    assert_eq!(
        console_resp.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    let html_bytes = axum::body::to_bytes(console_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8(html_bytes.to_vec()).unwrap();
    assert!(html.contains("o-mode 콘솔"));
    assert!(html.contains("/api/v1/ui/tree"));
    assert!(html.contains("/api/v1/ui/action"));
    assert!(html.contains("/api/v1/events/stream"));
    // MOCK-009 theme toggle: control, FOUC head script before styles, light tokens
    assert!(html.contains(r#"role="radiogroup" aria-label="화면 테마""#));
    for (mode, label) in [("system", "시스템"), ("dark", "다크"), ("light", "라이트")] {
        assert!(html.contains(&format!(
            r#"role="radio" aria-checked="false" tabindex="-1" data-mode="{mode}" aria-label="{label}""#
        )));
    }
    let fouc = html.find("omode_console_theme").expect("FOUC script");
    assert!(
        fouc < html.find("<style>").unwrap(),
        "theme script must run before styles"
    );
    assert!(html.contains(r#"<meta name="theme-color""#));
    assert!(html.contains(r#":root[data-theme="light"]"#));
    assert!(html.contains("--bg: #f6f8fa;"));
    assert!(!html.contains(r#"style="color-scheme: dark""#));

    // 2. D3=2 auth status: reads stay open, writes require Bearer token
    let (st, auth_anon) = send_json(&app, Method::GET, "/api/v1/auth/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(auth_anon["writeAuthRequired"], true);
    assert_eq!(auth_anon["readAuthRequired"], false);
    assert_eq!(auth_anon["authenticated"], false);
    assert_eq!(auth_anon["authMode"], "write-only");

    let (st, auth_ok) = send_json(
        &app,
        Method::GET,
        "/api/v1/auth/status",
        Some("console-write-secret"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(auth_ok["authenticated"], true);

    // Unauthenticated GETs succeed in D3=2 write-only mode
    for path in [
        "/api/v1/tracking",
        "/api/v1/ui/tree?tab=issues",
        "/api/v1/cross-view",
        "/api/v1/policy/roles",
        "/api/v1/policy/prompts",
        "/api/v1/policy/ste-orwell",
        "/api/v1/policy/intro",
        "/api/v1/sync/status?check=true",
    ] {
        let (st, _) = send_json(&app, Method::GET, path, None, None).await;
        assert_eq!(st, StatusCode::OK, "expected D3=2 read open for {path}");
    }

    // Unauthenticated writes return 401
    let (st, _) = send_json(&app, Method::POST, "/api/v1/check-public", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync",
        None,
        Some(json!({ "mode": "dry-run" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 3. Policy validation & save
    let (st, mut roles_doc) = send_json(&app, Method::GET, "/api/v1/policy/roles", None, None).await;
    assert_eq!(st, StatusCode::OK);

    // Reject the cursor ban (role models are free; cursor stays forbidden)
    let mut bad_roles = roles_doc.clone();
    for r in bad_roles["roles"].as_array_mut().unwrap() {
        if r["key"] == "designer" {
            r["program"] = json!("cursor");
        }
    }
    let (st, err) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/roles",
        Some("console-write-secret"),
        Some(bad_roles),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "policy_violation");

    // Save valid roles update + role prompt
    for r in roles_doc["roles"].as_array_mut().unwrap() {
        if r["key"] == "worker-mid" {
            r["duty"] = json!("Updated worker-mid duty");
        }
    }
    roles_doc
        .as_object_mut()
        .unwrap()
        .insert("rolePrompts".into(), json!({ "worker-mid": "# Updated prompt\n" }));
    let (st, saved) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/roles",
        Some("console-write-secret"),
        Some(roles_doc),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["promptsSaved"], 1);
    assert_eq!(
        std::fs::read_to_string(roles_dir.join("worker-mid.md")).unwrap(),
        "# Updated prompt\n"
    );

    // Reject programs policy if cursor alias is tampered
    let (st, mut progs_doc) =
        send_json(&app, Method::GET, "/api/v1/policy/programs", None, None).await;
    assert_eq!(st, StatusCode::OK);
    progs_doc["aliases"]["cursor"] = json!("codex");
    let (st, prog_err) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/programs",
        Some("console-write-secret"),
        Some(progs_doc),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(prog_err["error"], "policy_violation");

    // 4. Sync dry-run -> apply -> check (0 drift) -> backups -> restore
    let (st, dry) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync",
        Some("console-write-secret"),
        Some(json!({ "mode": "dry-run" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(dry["changedCount"].as_u64().unwrap() > 0);

    let (st, applied) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync",
        Some("console-write-secret"),
        Some(json!({ "mode": "apply" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(applied["changedCount"].as_u64().unwrap() > 0);
    assert!(herdr_roles_dir.join("worker-mid.md").exists());
    let synced_intro = std::fs::read_to_string(herdr_dir.join("agent").join("intro.md")).unwrap();
    assert!(synced_intro.contains("{{role}}") && synced_intro.contains("Raptor-3:"));

    // After apply, check reports 0 drift
    let (st, chk) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync",
        Some("console-write-secret"),
        Some(json!({ "mode": "check" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["changedCount"], 0);
    assert_eq!(chk["ok"], true);

    // Edit one synced file and apply again so a backup with manifest is created, then restore it
    std::fs::write(herdr_roles_dir.join("worker-mid.md"), "drifted content\n").unwrap();
    let (st, applied2) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync",
        Some("console-write-secret"),
        Some(json!({ "mode": "apply" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(applied2["changedCount"], 1);

    let (st, bks) = send_json(&app, Method::GET, "/api/v1/sync/backups", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let first_bk = bks["items"][0]["id"].as_str().unwrap().to_string();

    let (st, restored) = send_json(
        &app,
        Method::POST,
        "/api/v1/sync/restore",
        Some("console-write-secret"),
        Some(json!({ "backup": first_bk })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restored["ok"], true);
    assert_eq!(restored["restoredCount"], 1);
    assert_eq!(
        std::fs::read_to_string(herdr_roles_dir.join("worker-mid.md")).unwrap(),
        "drifted content\n"
    );

    // 5. POST /api/v1/check-public passes with 0 findings on temp clean repo
    let (st, cp) = send_json(
        &app,
        Method::POST,
        "/api/v1/check-public",
        Some("console-write-secret"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cp["ok"], true);
    assert_eq!(cp["findings"].as_array().unwrap().len(), 0);
    assert!(cp["scannedFiles"].as_u64().unwrap() > 0);
}

async fn test_app(token: Option<&str>) -> (TempDir, axum::Router) {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("omode-hub.db");
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        token.map(str::to_string),
        repo_policy_dir(),
    ));
    (tmp, app)
}

#[tokio::test]
async fn hub_api_errored_liveness_tracking_and_console_markers() {
    let (_tmp, app) = test_app(None).await;

    // Register two active agents
    for (uri, addr) in [("herdr://win/t201", "t201"), ("herdr://win/t202", "t202")] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/agents",
            None,
            Some(json!({
                "uri": uri,
                "address": addr,
                "role": "worker-high",
                "program": "grok",
                "status": "active"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Create issue with 2 doing TODOs
    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        None,
        Some(json!({
            "title": "Errored liveness verification",
            "by": "herdr://win/t101",
            "todos": [
                { "text": "Todo with explicit errored liveness", "state": "doing", "agent": "herdr://win/t201" },
                { "text": "Todo with errored runtime agent", "state": "doing", "agent": "herdr://win/t202" }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid = iss["id"].as_i64().unwrap();

    // Mark TODO 1 errored via progress endpoint while preserving heartbeat
    let fixed_hb = "2026-12-08T05:00:00Z";
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        None,
        Some(json!({ "last_heartbeat": fixed_hb, "progress_note": "Initial run" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, err_td) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        None,
        Some(json!({
            "liveness": "errored",
            "progress_note": "Build failed with exit 101",
            "evidence": { "error": true, "error_reason": "cargo test panic" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(err_td["liveness"], "errored");
    assert_eq!(err_td["last_heartbeat"], fixed_hb);

    // Mark agent t202 status=errored
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        None,
        Some(json!({
            "uri": "herdr://win/t202",
            "address": "t202",
            "status": "errored"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // GET /api/v1/tracking reports both under errored_todos
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?status=open&stale_sec=300", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr["summary"]["errored_count"], 2);
    let errs = tr["errored_todos"].as_array().unwrap();
    assert_eq!(errs.len(), 2);
    assert!(errs.iter().any(|a| a["todo_n"] == 1 && a["liveness"] == "errored" && a["reason"] == "cargo test panic"));
    assert!(errs.iter().any(|a| a["todo_n"] == 2 && a["liveness"] == "errored" && a["agent_status"] == "errored"));

    // Explicit push recovery to active clears stale error evidence on TODO 1
    let (st, rec) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        None,
        Some(json!({ "liveness": "active", "progress_note": "Fixed and re-running" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec["liveness"], "active");
    assert!(rec["evidence"].get("error").is_none());
    assert!(rec["evidence"].get("error_reason").is_none());

    let (st, tr2) = send_json(&app, Method::GET, "/api/v1/tracking?status=open&stale_sec=300", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr2["summary"]["errored_count"], 1);

    // Embedded /console is now the universal SDUI DOM renderer with hook.ingest SSE listener
    let console_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(console_resp.status(), StatusCode::OK);
    let body = String::from_utf8(
        axum::body::to_bytes(console_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(body.contains("/api/v1/ui/tree"));
    assert!(body.contains("/api/v1/ui/action"));
    assert!(body.contains("'hook.ingest'"));
    // Legacy client-side domain renderers are deleted from console.html
    assert!(!body.contains("renderIssueTimeline"));
    assert!(!body.contains("computeDynamicStages"));
    assert!(!body.contains("needsMockupStage"));
    assert!(!body.contains("computeStage("));

    // MOCK-006 v3 + MOCK-005 v3 wide Kanban parity & errored attention markers
    let wide_drawer = "%7B%22issue_drawer%22%3Atrue%7D";
    let (st, wide_tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=wide&state={wide_drawer}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wide_str = serde_json::to_string(&wide_tree).unwrap();
    assert!(wide_str.contains("\"type\":\"grid\""));
    assert!(wide_str.contains("\"columns\":3"));
    assert!(wide_str.contains("오류"));
    assert!(wide_str.contains("칸반"));
    assert!(wide_str.contains("목록"));
    assert!(!wide_str.contains("에이전트별"));
    assert!(wide_str.contains("지난 이슈"));
    assert!(!wide_str.contains("/api/v1/tracking"));
    assert!(wide_str.contains("\"key\":\"m6_pulse\""));

    let list_state = "%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22full%22%7D";
    let (st, list_tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=wide&state={list_state}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let list_str = serde_json::to_string(&list_tree).unwrap();
    assert!(list_str.contains("\"type\":\"collapsible\""));
    assert!(list_str.contains("오류"));
}

#[tokio::test]
async fn hub_api_hooks_ingest_auth_redaction_precedence_and_sse() {
    let (_tmp, app) = test_app(Some("hook-write-token")).await;

    // 1. D3 write auth rejects unauthenticated POST /api/v1/hooks/ingest with 401
    let (st, unauth) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        None,
        Some(json!({ "event": "PreToolUse", "cli": "grok" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["error"], "unauthorized");

    // 2. Unsupported hook event returns 400
    let (st, bad) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({ "event": "TotallyUnknownHook" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"], "invalid_hook_event");

    // 3. Setup agent + open issue/TODO
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some("hook-write-token"),
        Some(json!({
            "uri": "herdr://wsl/t301",
            "address": "wsl/t301",
            "role": "worker-high",
            "program": "grok",
            "status": "active"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some("hook-write-token"),
        Some(json!({
            "title": "Hook telemetry integration",
            "by": "herdr://win/t101",
            "todos": [
                { "text": "Ingest native hooks", "state": "doing", "agent": "herdr://wsl/t301" }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let iid = iss["id"].as_i64().unwrap();

    // Agent sends an explicit push note first
    let (st, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        Some("hook-write-token"),
        Some(json!({
            "source": "push",
            "phase": "implementing",
            "progress_note": "Implementing hook ingest handler"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Subscribe to live SSE (D3 write-only mode allows read SSE without token)
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_task = tokio::spawn(async move {
        read_sse_until(
            sse_resp.into_body(),
            |s| s.contains("event: hook.ingest") && s.contains("\"event\":\"StopFailure\""),
            2000,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 4. PreToolUse with camelCase aliases + synthetic secret in command -> redacted & preserves push note
    let synth_key = format!("{}-{}", "sk", "testSecretPayload9876543210abcdef");
    let synth_cmd = format!("curl -H 'Authorization: {} {}' https://api.example.com", "Bearer", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig1234567890");
    let (st, h1) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({
            "hookEventName": "pre_tool_use",
            "cli": "grok",
            "agent": "wsl/t301",
            "sessionId": "sess-301",
            "toolName": "Shell",
            "toolInput": { "command": format!("API_KEY={synth_key} {synth_cmd}") }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h1["ok"], true);
    assert_eq!(h1["todo_updated"], true);
    assert_eq!(h1["agent_updated"], true);
    assert_eq!(h1["event"], "PreToolUse");
    assert_eq!(h1["liveness"], "active");
    let h1_str = serde_json::to_string(&h1).unwrap();
    assert!(!h1_str.contains(&synth_key), "secret leaked in hook response: {h1_str}");
    assert!(!h1_str.contains("sig1234567890"), "jwt leaked in hook response: {h1_str}");
    assert!(h1_str.contains("[REDACTED]"));
    // Explicit push note preserved while evidence.last_tool is recorded
    assert_eq!(h1["todo"]["progress_note"], "Implementing hook ingest handler");
    assert_eq!(h1["todo"]["evidence"]["last_tool"], "Shell");
    assert_eq!(h1["todo"]["evidence"]["telemetry_source"], "hook");

    // 5. Passive progress update cannot overwrite push note or fresh hook liveness, and ignores spinner noise
    let (st, passive) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{iid}/todos/1/progress"),
        Some("hook-write-token"),
        Some(json!({
            "source": "passive",
            "progress_note": "⠋ Thinking...",
            "liveness": "unreported_idle"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(passive["progress_note"], "Implementing hook ingest handler");
    assert_eq!(passive["liveness"], "active");

    // 6. Subagent StopFailure does NOT mark parent TODO or parent agent errored
    let (st, sub_stop) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({
            "event": "StopFailure",
            "cli": "grok",
            "agent_uri": "herdr://wsl/t301",
            "subagent_type": "Explore",
            "error": "subagent timed out"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sub_stop["liveness"], "active");
    assert_eq!(sub_stop["todo"]["liveness"], "active");
    assert_eq!(sub_stop["todo"]["progress_note"], "Implementing hook ingest handler");

    // 7. Main agent StopFailure supersedes note, sets liveness=errored, sets runtime_agents.status=errored
    let synth_err_token = format!("{}_{}", "ghp", "1234567890abcdefghijklmnopqrstuvwxyz");
    let (st, fail) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({
            "event": "StopFailure",
            "cli": "codex",
            "agent_uri": "herdr://wsl/t301",
            "error": format!("API rate limit exceeded token={synth_err_token}")
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fail["liveness"], "errored");
    assert_eq!(fail["todo"]["liveness"], "errored");
    let fail_str = serde_json::to_string(&fail).unwrap();
    assert!(!fail_str.contains(&synth_err_token), "token leaked: {fail_str}");
    assert!(fail_str.contains("[REDACTED]"));

    // Verify tracking flags errored_todos
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?status=open&stale_sec=300", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr["summary"]["errored_count"], 1);
    assert_eq!(tr["errored_todos"][0]["issue_id"], iid);
    assert_eq!(tr["errored_todos"][0]["agent_status"], "errored");

    // Verify SSE received redacted hook.ingest StopFailure
    let sse_text = sse_task.await.unwrap();
    assert!(sse_text.contains("event: hook.ingest"), "SSE: {sse_text}");
    assert!(!sse_text.contains(&synth_key), "SSE leaked synth_key: {sse_text}");
    assert!(!sse_text.contains(&synth_err_token), "SSE leaked synth_err_token: {sse_text}");

    // 8. Subsequent PreToolUse recovers liveness from errored -> active and agent status -> working
    let (st, recover) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({
            "event": "PreToolUse",
            "cli": "claude",
            "agent_uri": "herdr://wsl/t301",
            "tool_name": "Read",
            "tool_input": { "file_path": "/path/to/crates/omode-hub/src/db.rs" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(recover["liveness"], "active");
    assert_eq!(recover["todo"]["liveness"], "active");
    assert!(recover["todo"]["evidence"].get("error").is_none());

    let (st, tr_after) = send_json(&app, Method::GET, "/api/v1/tracking?status=open&stale_sec=300", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr_after["summary"]["errored_count"], 0);

    // 9. Unmatched hook still returns 200 with matched=false and writes audit event
    let (st, unm) = send_json(
        &app,
        Method::POST,
        "/api/v1/hooks/ingest",
        Some("hook-write-token"),
        Some(json!({
            "event": "SessionStart",
            "cli": "grok",
            "session_id": "unmatched-sess-999"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(unm["todo_updated"], false);
    assert_eq!(unm["agent_updated"], false);
    assert!(unm["event_id"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn hub_api_q83_embed_doc_viewer_and_answer_sse() {
    let (_tmp, app) = test_app(Some("q83-write-token")).await;

    // 1. GET /console?embed=1&runtime=paseo returns 200 without X-Frame-Options and includes embed + postMessage hooks
    let embed_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console?embed=1&runtime=paseo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(embed_resp.status(), StatusCode::OK);
    assert!(
        embed_resp.headers().get("x-frame-options").is_none(),
        "embed console must not set X-Frame-Options"
    );
    let embed_html = String::from_utf8(
        axum::body::to_bytes(embed_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(embed_html.contains("html.embed .top"));
    assert!(embed_html.contains("omode:focus-agent"));
    assert!(embed_html.contains("omode:open-doc"));
    assert!(embed_html.contains("'doc.answered'"));
    assert!(embed_html.contains("'question.answered'"));

    // 2. PUT /api/v1/docs stores html_content; GET /api/v1/docs omits html_content bloat
    let doc_html_v1 = "<!doctype html><html><body><div class=\"dn\"><div class=\"dn-send\"></div><span class=\"dn-msg\"></span></div><h1>Mock v1</h1></body></html>";
    let (st, put_doc) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some("q83-write-token"),
        Some(json!({
            "path": "/path/to/MOCK-099.html",
            "id": "MOCK-099",
            "kind": "mockup",
            "title": "Embed & Doc Viewer Mock",
            "owner": "herdr://wsl/t101",
            "state": "review",
            "html_content": doc_html_v1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(put_doc["id"], "MOCK-099");

    let (st, docs_list) = send_json(&app, Method::GET, "/api/v1/docs", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let items = docs_list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert!(
        items[0].get("html_content").is_none(),
        "GET /api/v1/docs should not serialize html_content"
    );

    // Metadata-only POST /api/v1/docs preserves stored html_content
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        Some("q83-write-token"),
        Some(json!({
            "path": "/path/to/MOCK-099.html",
            "state": "final"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 3. GET /doc?p=<path> and GET /doc?p=<id> serve HTML with injected script and no X-Frame-Options
    for uri in [
        "/doc?p=%2Fpath%2Fto%2FMOCK-099.html",
        "/doc?p=MOCK-099",
        "/doc?p=mock-099",
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "uri={uri}");
        assert!(resp.headers().get("x-frame-options").is_none());
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("Mock v1"), "uri={uri}");
        assert!(html.contains("window.OMODE_DOC="));
        assert!(html.contains("window.OMODE_DOC_ID=\"MOCK-099\""));
        assert!(html.contains("/api/v1/docs/answer"));
        assert!(html.contains("에이전트에게 보내기"));
    }

    // PUT /api/v1/docs/content updates HTML content
    let doc_html_v2 = "<!doctype html><html><body><div class=\"dn\"><div class=\"dn-send\"></div><span class=\"dn-msg\"></span></div><h1>Mock v2</h1></body></html>";
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs/content",
        Some("q83-write-token"),
        Some(json!({
            "doc_id": "MOCK-099",
            "html_content": doc_html_v2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let resp_v2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/doc?p=MOCK-099")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_v2.status(), StatusCode::OK);
    let html_v2 = String::from_utf8(
        axum::body::to_bytes(resp_v2.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_v2.contains("Mock v2"));

    // Missing doc returns 404
    let resp_404 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/doc?p=NO-SUCH-DOC")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_404.status(), StatusCode::NOT_FOUND);

    // 4. POST /api/v1/docs/answer enforces D3 write auth
    let (st_unauth, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        None,
        Some(json!({ "path": "/path/to/MOCK-099.html", "text": "D1=1 D2=2" })),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // Create a question to also verify question.answered SSE payload
    let (st, q_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some("q83-write-token"),
        Some(json!({
            "text": "Proceed with single UI?",
            "from": "herdr://wsl/t101",
            "issue": 110,
            "todo": 5,
            "opts": ["Yes", "No"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_created["id"].as_i64().unwrap();

    // Open SSE stream before posting doc.answered and question.answered
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_task = tokio::spawn(read_sse_until(
        sse_resp.into_body(),
        |buf| buf.contains("event: doc.answered") && buf.contains("event: question.answered"),
        2000,
    ));
    tokio::time::sleep(Duration::from_millis(25)).await;

    // 5. POST /api/v1/docs/answer with Bearer token -> 201 + SSE doc.answered
    let (st, doc_ans) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some("q83-write-token"),
        Some(json!({
            "path": "/path/to/MOCK-099.html",
            "doc_id": "MOCK-099",
            "text": "D1=1 D2=2 확정",
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(doc_ans["ok"], true);
    assert_eq!(doc_ans["to"], "herdr://wsl/t101");
    assert_eq!(doc_ans["doc_id"], "MOCK-099");

    // 6. POST /api/v1/questions/{id}/answer -> 200 + SSE question.answered with text/from/to
    let (st, q_ans) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/questions/{qid}/answer"),
        Some("q83-write-token"),
        Some(json!({
            "choice": 1,
            "label": "Yes",
            "text": "Ship single UI now",
            "by": "console"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q_ans["status"], "answered");

    let sse_text = sse_task.await.unwrap();
    assert!(sse_text.contains("event: doc.answered"), "SSE: {sse_text}");
    assert!(sse_text.contains("\"to\":\"herdr://wsl/t101\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"text\":\"D1=1 D2=2 확정\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"doc_id\":\"MOCK-099\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"path\":\"/path/to/MOCK-099.html\""), "SSE: {sse_text}");

    assert!(sse_text.contains("event: question.answered"), "SSE: {sse_text}");
    assert!(sse_text.contains("\"text\":\"Ship single UI now\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"from\":\"herdr://wsl/t101\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"to\":\"herdr://wsl/t101\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"by\":\"console\""), "SSE: {sse_text}");
}

#[tokio::test]
async fn hub_api_policy_intro_get_put_d3_auth_and_validation() {
    let tmp = TempDir::new().unwrap();
    let repo_root = tmp.path().join("repo");
    let policy_dir = repo_root.join("policy");
    let roles_dir = repo_root.join("roles");
    let real_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    copy_dir_files(&real_root.join("policy"), &policy_dir);
    copy_dir_files(&real_root.join("roles"), &roles_dir);

    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = HubDb::connect(data_dir.join("intro.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(
        AppState::new(
            db,
            data_dir.display().to_string(),
            Some("intro-write-secret".into()),
            policy_dir.clone(),
        )
        .with_roles_dir(Some(roles_dir))
        .with_repo_root(Some(repo_root)),
    );

    // 1. D3 write-only mode allows unauthenticated GET /api/v1/policy/intro
    let (st, intro) = send_json(&app, Method::GET, "/api/v1/policy/intro", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let content = intro["content"].as_str().unwrap();
    for ph in [
        "{{role}}",
        "{{up}}",
        "{{skill_path}}",
        "{{omode_cmd}}",
        "{{hc_cmd}}",
        "{{wsl_note}}",
    ] {
        assert!(content.contains(ph), "missing placeholder {ph}");
    }
    assert!(content.contains("STE-Orwell"));
    assert!(content.contains("Questions tab"));
    assert!(content.contains("Raptor-3:"));
    assert_eq!(intro["placeholders"].as_array().unwrap().len(), 6);

    // 2. PUT /api/v1/policy/intro rejects unauthenticated write with 401
    let (st, unauth) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/intro",
        None,
        Some(json!({ "content": content })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["error"], "unauthorized");

    // 3. PUT /api/v1/policy/intro rejects missing placeholders with 400
    let (st, bad) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/intro",
        Some("intro-write-secret"),
        Some(json!({ "content": "[o-mode] Role: {{role}}. Missing rest." })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"], "policy_violation");

    // 4. Valid PUT /api/v1/policy/intro persists and is returned by subsequent GET
    let updated = format!("{content}# updated-marker\n");
    let (st, saved) = send_json(
        &app,
        Method::PUT,
        "/api/v1/policy/intro",
        Some("intro-write-secret"),
        Some(json!({ "content": updated })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["name"], "intro");
    assert_eq!(saved["storage"], "policy-dir");
    assert!(saved["eventId"].as_i64().unwrap() > 0);

    let (st, reloaded) = send_json(&app, Method::GET, "/api/v1/policy/intro", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(reloaded["content"].as_str().unwrap().contains("# updated-marker"));
    assert!(
        std::fs::read_to_string(policy_dir.join("intro.md"))
            .unwrap()
            .contains("# updated-marker")
    );

    // 5. Read-only policy_dir falls back to data-overlay for PUT and GET
    let ro_dir = tmp.path().join("ro-policy");
    copy_dir_files(&policy_dir, &ro_dir);
    let mut perms = std::fs::metadata(ro_dir.join("roles.json"))
        .unwrap()
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(ro_dir.join("roles.json"), perms).unwrap();
    let ro_data = tmp.path().join("ro-data");
    std::fs::create_dir_all(&ro_data).unwrap();
    let ro_db = HubDb::connect(ro_data.join("ro.db").to_str().unwrap())
        .await
        .unwrap();
    let ro_app = build_router(AppState::new(
        ro_db,
        ro_data.display().to_string(),
        Some("intro-write-secret".into()),
        ro_dir.clone(),
    ));
    let overlay_text = format!("{content}# overlay-marker\n");
    let (st, ov_saved) = send_json(
        &ro_app,
        Method::PUT,
        "/api/v1/policy/intro",
        Some("intro-write-secret"),
        Some(json!({ "content": overlay_text })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov_saved["storage"], "data-overlay");
    let (st, ov_got) = send_json(&ro_app, Method::GET, "/api/v1/policy/intro", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov_got["storage"], "data-overlay");
    assert!(ov_got["content"].as_str().unwrap().contains("# overlay-marker"));
}

fn collect_node_types(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(map) => {
            if let Some(t) = map.get("type").and_then(Value::as_str) {
                out.insert(t.to_string());
            }
            for val in map.values() {
                collect_node_types(val, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_node_types(item, out);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn hub_api_sdui_tree_all_10_tabs_13_primitives_and_actions() {
    let tmp = TempDir::new().unwrap();
    let repo_root = tmp.path().join("repo");
    let policy_dir = repo_root.join("policy");
    let roles_dir = repo_root.join("roles");
    let real_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    copy_dir_files(&real_root.join("policy"), &policy_dir);
    copy_dir_files(&real_root.join("roles"), &roles_dir);

    let herdr_dir = tmp.path().join("herdr");
    let herdr_roles_dir = herdr_dir.join("roles");
    std::fs::create_dir_all(&herdr_roles_dir).unwrap();
    let backup_dir = tmp.path().join("backups");
    let local_cfg_path = tmp.path().join("local.json");
    let local_cfg = json!({
        "backupDir": backup_dir.to_string_lossy(),
        "targets": {
            "herdr": {
                "enabled": true,
                "rolesDir": herdr_roles_dir.to_string_lossy(),
                "programsJson": herdr_dir.join("programs.json").to_string_lossy(),
                "batonJson": herdr_dir.join("baton.json").to_string_lossy()
            }
        }
    });
    std::fs::write(&local_cfg_path, serde_json::to_string_pretty(&local_cfg).unwrap()).unwrap();

    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = HubDb::connect(data_dir.join("sdui.db").to_str().unwrap())
        .await
        .unwrap();
    let tok = "sdui-write-secret";
    let app = build_router(
        AppState::new(
            db,
            data_dir.display().to_string(),
            Some(tok.into()),
            policy_dir.clone(),
        )
        .with_roles_dir(Some(roles_dir))
        .with_repo_root(Some(repo_root))
        .with_local_config_path(Some(local_cfg_path)),
    );

    // Seed rich runtime state: issue with 4 done todos (>3 fold), 2 parallel doing todos (fork-join),
    // 1 blocked todo with doc evidence + sub-steps, plus a question, agent, and doc.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 125, "title": "Single SDUI Engine", "project": "o-mode-core", "owner": "herdr://wsl/t101" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    for i in 1..=4 {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/125/todos",
            Some(tok),
            Some(json!({
                "text": format!("Done step {i}"),
                "state": "done",
                "agent": "herdr://wsl/t14q",
                "phase": if i == 1 { "plan" } else { "implement" }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    for (who, title) in [
        ("herdr://wsl/t14q", "Parallel worker A"),
        ("paseo://host/a2", "Parallel worker B"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/125/todos",
            Some(tok),
            Some(json!({
                "text": title,
                "state": "doing",
                "agent": who,
                "phase": "implement",
                "steps": [
                    { "id": "s1", "text": "write module", "done": true, "at": "2026-12-08T08:00:00Z" },
                    { "id": "s2", "text": "run tests", "done": false, "at": "2026-12-08T08:05:00Z" }
                ],
                "evidence": { "doc": "MOCK-005", "commit": "abc1234", "tests": "24 passed" }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let (st, q_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "Approve SDUI engine?",
            "from": "herdr://wsl/t101",
            "issue": 125,
            "opts": ["Approve", "Revise"],
            "rec": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_res["id"].as_i64().unwrap();

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(tok),
        Some(json!({
            "uri": "herdr://wsl/t101",
            "role": "planner",
            "state": "working",
            "cwd": "/path/to/o-mode-core"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/MOCK-005.html",
            "id": "MOCK-005",
            "kind": "mockup",
            "title": "Cross-surface SDUI",
            "owner": "herdr://wsl/t101",
            "state": "final"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. Fetch all 10 tabs and collect all 13 primitive types
    let mut seen_types = std::collections::BTreeSet::new();
    let all_tabs = [
        "issues", "questions", "agents", "docs", "events",
        "roles", "baton", "programs", "sync", "security",
    ];
    for tab in all_tabs {
        let (st, tree) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/ui/tree?tab={tab}&viewport=wide"),
            Some(tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "tab={tab}");
        assert_eq!(tree["version"], 1, "tab={tab}");
        assert_eq!(tree["tab"], tab);
        assert_eq!(tree["tabs"].as_array().unwrap().len(), 10);
        collect_node_types(&tree["header"], &mut seen_types);
        collect_node_types(&tree["banners"], &mut seen_types);
        collect_node_types(&tree["body"], &mut seen_types);
    }

    // Also inspect issues list + full density (triggers done fold >3 + parallel fork-join + sub-steps collapsible)
    let full_list_state = "%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22full%22%7D";
    let (st, full_issues) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=wide&state={full_list_state}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    collect_node_types(&full_issues["body"], &mut seen_types);
    let full_issues_json = serde_json::to_string(&full_issues["body"]).unwrap();
    assert!(full_issues_json.contains("병렬 실행"), "expected fork-join parallel block");
    assert!(full_issues_json.contains("✓ 3건 완료"), "expected >3 done fold");
    assert!(full_issues_json.contains("MOCK-005"), "expected doc evidence chip");

    for prim in [
        "stack", "grid", "card", "collapsible", "text", "badge", "button",
        "input", "textarea", "select", "toggle", "table", "kv",
    ] {
        assert!(
            seen_types.contains(prim),
            "missing SDUI primitive `{prim}`; seen={seen_types:?}"
        );
    }

    // 2. Compact viewport + paseo runtime emits ONLY 4 core tabs, empty header Stack, and omits Kanban/에이전트별
    let (st, compact_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=issues&viewport=compact&runtime=paseo",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(compact_tree["viewport"], "compact");
    assert_eq!(compact_tree["runtime"], "paseo");
    let compact_tabs = compact_tree["tabs"].as_array().unwrap();
    let compact_tab_ids: Vec<&str> = compact_tabs.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(compact_tab_ids, vec!["issues", "questions", "agents", "docs"]);
    assert_eq!(compact_tabs[2]["label"], "관계");
    assert_eq!(compact_tree["header"]["type"], "stack");
    assert_eq!(compact_tree["header"]["children"].as_array().unwrap().len(), 0);
    let compact_json = serde_json::to_string(&compact_tree["body"]).unwrap();
    assert!(!compact_json.contains("\"label\":\"칸반\""), "compact viewport must omit Kanban toggle");
    assert!(!compact_json.contains("에이전트별"), "must drop 에이전트별 clutter");
    assert!(!compact_json.contains("/api/v1/tracking"), "must strip outer API subtitle");

    // 2b. Wide header omits SQLite WAL, 0/0 empty runtimes, and '동기화: 호스트 전용'
    let (st, wide_issues_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=issues&viewport=wide",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wide_hdr_str = serde_json::to_string(&wide_issues_tree["header"]).unwrap();
    assert!(!wide_hdr_str.contains("SQLite WAL"), "wide header must remove SQLite WAL");
    assert!(!wide_hdr_str.contains("0/0"), "wide header must omit empty 0/0 runtimes");
    assert!(!wide_hdr_str.contains("호스트 전용"), "wide header must remove 동기화: 호스트 전용");
    assert!(wide_hdr_str.contains("Herdr 1/1"), "wide header keeps active runtime badge");
    let wide_tabs = wide_issues_tree["tabs"].as_array().unwrap();
    assert_eq!(wide_tabs.len(), 10);
    assert_eq!(wide_tabs[0]["group"], "core");
    assert_eq!(wide_tabs[3]["group"], "core");
    assert_eq!(wide_tabs[4]["group"], "settings");
    assert_eq!(wide_tabs[4]["id"], "events");

    // 2c. tab=rel alias maps to agents (관계) with MOCK-002 v7 location boxes & 1-click agent_row focus
    let (st, rel_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=rel&viewport=compact",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rel_tree["tab"], "agents");
    let rel_str = serde_json::to_string(&rel_tree["body"]).unwrap();
    assert!(!rel_str.contains("조회 전용"), "관계 tab must remove 조회 전용 boilerplate");
    assert!(rel_str.contains("\"variant\":\"agent_row\""), "관계 tab must render MOCK-002 2-line clickable agent rows");
    assert!(rel_str.contains("\"name\":\"focus_agent\""), "관계 tab must keep 1-click focus_agent action");
    assert!(rel_str.contains("\"type\":\"collapsible\""), "관계 tab must render collapsible location boxes");
    assert!(rel_str.contains("locbox:root:0:"), "root locbox key must include parent scope");

    // 2d. Docs tab uses MOCK-006 v3 segmented filter + conclusion rows + strips API subtitle
    let (st, docs_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=docs&viewport=compact",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let docs_str = serde_json::to_string(&docs_tree["body"]).unwrap();
    assert!(!docs_str.contains("/api/v1/docs"), "문서 tab must strip API subtitle");
    assert!(docs_str.contains("\"key\":\"m6_dtb\""), "문서 tab must render MOCK-006 1-row toolbar");
    assert!(docs_str.contains("결정 · 목업"), "문서 tab must show 결정 · 목업 filter");

    // 2e. Questions tab uses MOCK-006 v3 segmented queue + strips API subtitle
    let (st, qs_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=questions&viewport=compact",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let qs_str = serde_json::to_string(&qs_tree["body"]).unwrap();
    assert!(!qs_str.contains("/api/v1/questions"), "질문 tab must strip API subtitle");
    assert!(qs_str.contains("\"key\":\"m6_qseg\""), "질문 tab must render MOCK-006 segmented queue");
    assert!(qs_str.contains("대기 "), "질문 tab must show 대기 tab");

    // 2f. Round 2 reviewer & UX fixes:
    // (1) Compact viewport coerces non-core settings tabs to 'issues' with active tab highlight
    for settings_tab in ["events", "roles", "security", "sync"] {
        let (st, coerced) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/ui/tree?tab={settings_tab}&viewport=compact"),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(coerced["tab"], "issues", "compact must coerce {settings_tab} to issues");
        let active_cnt = coerced["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["active"] == true)
            .count();
        assert_eq!(active_cnt, 1, "compact must always have exactly 1 active tab");
        assert_eq!(coerced["body"]["key"], "panel_issues");
    }

    // (2) Issues tab uses 4-column issues_fleet + seg_density and NEVER leaks raw tool commands / progress_note
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/125/todos",
        Some(tok),
        Some(json!({
            "text": "Clean human TODO title",
            "state": "doing",
            "agent": "herdr://wsl/t14q",
            "phase": "verify",
            "progress_note": "Run cargo test --secret-flag",
            "evidence": { "last_tool": "Bash git status -sb" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    for state_q in [
        "",
        "&state=%7B%22issue_density%22%3A%22full%22%2C%22issue_layout%22%3A%22list%22%7D",
    ] {
        let (st, iss_tree) = send_json(
            &app,
            Method::GET,
            &format!("/api/v1/ui/tree?tab=issues&viewport=compact{state_q}"),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let body_s = serde_json::to_string(&iss_tree["body"]).unwrap();
        assert!(body_s.contains("\"key\":\"m6_pulse\""), "issues must emit MOCK-006 1-row pulse bar");
        assert!(body_s.contains("\"key\":\"m6_drawer_btn\""), "issues must emit ⌕ drawer button");
        assert!(!body_s.contains("Bash git status -sb"), "must NEVER render raw evidence.last_tool");
        assert!(!body_s.contains("Run cargo test --secret-flag"), "must NEVER render raw command progress_note");
    }

    // (3) Sibling parents at equal depth get distinct parent-scoped locbox keys
    for (uri, parent, proj) in [
        ("herdr://wsl/p1", None, "/path/to/repo-a"),
        ("herdr://wsl/p2", None, "/path/to/repo-a"),
        ("herdr://wsl/c1", Some("herdr://wsl/p1"), "/path/to/repo-b"),
        ("herdr://wsl/c2", Some("herdr://wsl/p2"), "/path/to/repo-b"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/agents",
            Some(tok),
            Some(json!({
                "uri": uri,
                "role": "worker-mid",
                "state": "working",
                "project": proj,
                "parent_uri": parent
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, sib_rel) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=agents&viewport=compact",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sib_rel_s = serde_json::to_string(&sib_rel["body"]).unwrap();
    assert!(sib_rel_s.contains("locbox:herdr://wsl/p1:1:"), "child locbox must include parent p1 URI");
    assert!(sib_rel_s.contains("locbox:herdr://wsl/p2:1:"), "child locbox must include parent p2 URI");

    // (4) Docs tab does not silently truncate at 40 when >40 docs exist
    for i in 1..=44 {
        let (st, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/docs",
            Some(tok),
            Some(json!({
                "path": format!("/path/to/RPT-{i:03}.html"),
                "id": format!("RPT-{i:03}"),
                "kind": "progress",
                "title": format!("Report item {i}"),
                "state": "final"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, many_docs) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=docs&viewport=compact&state=%7B%22doc_fold_open%22%3Atrue%7D",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let many_docs_s = serde_json::to_string(&many_docs["body"]).unwrap();
    assert!(many_docs_s.contains("\"key\":\"m6_doc_fold\""), "docs tab must fold >7 docs under m6_doc_fold");
    let doc_cards = many_docs_s.matches("\"key\":\"m6_dr:plain:/path/to/").count()
        + many_docs_s.matches("\"key\":\"m6_dr:conc:/path/to/").count();
    assert_eq!(doc_cards, 45, "docs tab must render all 45 docs when fold is expanded without truncating at 40");

    // 3. POST /api/v1/ui/action enforces D3 write auth (401 without token)
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        None,
        Some(json!({ "action": "check_public" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. Unknown action returns 400
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({ "action": "no_such_action" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. answer_question via SDUI action marks question answered & clears local input key
    let (st, ans_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "answer_question",
            "payload": { "id": qid, "choice": 1 },
            "fields": { format!("q_txt_{qid}"): "Ship it" },
            "tab": "questions",
            "viewport": "wide"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ans_res["ok"], true);
    let ck = ans_res["clear_keys"].as_array().unwrap();
    assert!(ck.iter().any(|v| v.as_str() == Some(&format!("q_txt_{qid}"))));
    assert_eq!(ans_res["tree"]["tab"], "questions");

    // 6. save_role allows free models; cursor is normalized to grok
    let (st, ok_role) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_role",
            "payload": { "key": "planner" },
            "fields": {
                "role_program:planner": "cursor",
                "role_model:planner": "gpt-4o",
                "role_effort:planner": "low"
            },
            "tab": "roles"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ok_role}");
    assert_eq!(ok_role["ok"], true);
    let (_, planner) = send_json(&app, Method::GET, "/api/v1/roles/planner", Some(tok), None).await;
    assert_eq!(planner["program"], "grok");
    assert_eq!(planner["model"], "gpt-4o");
    assert_eq!(planner["effort"], "low");
    assert!(!ok_role["tree"]["banners"].as_array().unwrap().is_empty());

    // dismiss_saved clears saved banner
    let (st, dis_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({ "action": "dismiss_saved", "tab": "roles" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dis_res["ok"], true);

    // 7. save_intro rejects missing placeholders and accepts valid update
    let (st, bad_intro) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_intro",
            "fields": { "policy_intro_content": "incomplete intro" },
            "tab": "security"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad_intro["error"], "policy_violation");

    // 8. check_public via SDUI action succeeds with 0 findings on clean repo copy
    let (st, cp_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({ "action": "check_public", "tab": "security" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cp_res["ok"], true);
    assert!(cp_res["message"].as_str().unwrap().contains("0 findings"));
}

#[tokio::test]
async fn hub_api_sdui_p1_security_auth_clear_keys_and_sync_invalidation() {
    let tmp = TempDir::new().unwrap();
    let repo_root = tmp.path().join("repo");
    let policy_dir = repo_root.join("policy");
    let roles_dir = repo_root.join("roles");
    std::fs::create_dir_all(repo_root.join("crates")).unwrap();
    let real_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    copy_dir_files(&real_root.join("policy"), &policy_dir);
    copy_dir_files(&real_root.join("roles"), &roles_dir);

    let herdr_dir = tmp.path().join("herdr");
    let herdr_roles_dir = herdr_dir.join("roles");
    std::fs::create_dir_all(&herdr_roles_dir).unwrap();
    let backup_dir = tmp.path().join("backups");
    let local_cfg_path = tmp.path().join("local.json");
    let local_cfg = json!({
        "backupDir": backup_dir.to_string_lossy(),
        "targets": {
            "herdr": {
                "enabled": true,
                "rolesDir": herdr_roles_dir.to_string_lossy(),
                "programsJson": herdr_dir.join("programs.json").to_string_lossy(),
                "batonJson": herdr_dir.join("baton.json").to_string_lossy()
            }
        }
    });
    std::fs::write(&local_cfg_path, serde_json::to_string_pretty(&local_cfg).unwrap()).unwrap();

    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = HubDb::connect(data_dir.join("sdui_p1.db").to_str().unwrap())
        .await
        .unwrap();
    let tok = "p1-write-secret";
    let app = build_router(
        AppState::new(
            db,
            data_dir.display().to_string(),
            Some(tok.into()),
            policy_dir.clone(),
        )
        .with_roles_dir(Some(roles_dir))
        .with_repo_root(Some(repo_root.clone()))
        .with_local_config_path(Some(local_cfg_path)),
    );

    // P1 #1: check_public masks finding.match before cache/render AND gates results behind can_write
    let synthetic_secret = ["gh", "p_", "SyntheticTokenValue1234567890abcdef"].concat();
    let leak_file = repo_root.join("crates").join("leak_fixture.txt");
    std::fs::write(&leak_file, format!("token = {synthetic_secret}\n")).unwrap();

    let (st, cp_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({ "action": "check_public", "tab": "security" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let auth_sec_json = serde_json::to_string(&cp_res["tree"]["body"]).unwrap();
    assert!(auth_sec_json.contains("발견 1건"), "expected finding count for authenticated writer");
    assert!(auth_sec_json.contains("***[redacted]"), "expected masked finding match");
    assert!(
        !auth_sec_json.contains(&synthetic_secret),
        "raw secret must never be returned in SDUI tree"
    );

    // Unauthenticated D3=2 viewer must not see cached check_public findings at all
    let (st, unauth_sec) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=security&viewport=wide",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let unauth_sec_json = serde_json::to_string(&unauth_sec["body"]).unwrap();
    assert!(!unauth_sec_json.contains(&synthetic_secret));
    assert!(!unauth_sec_json.contains("[redacted]"));
    assert!(!unauth_sec_json.contains("발견 1건"));
    std::fs::remove_file(&leak_file).unwrap();

    // P1 #2 + #3: save_role returns clear_keys, sets banner_saved only for writers with write_gated dismiss
    let (st, role_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_role",
            "payload": { "key": "planner" },
            "fields": {
                "role_program:planner": "grok",
                "role_model:planner": "gemini-4-neon",
                "role_effort:planner": "high",
                "role_duty:planner": "Updated planner duty"
            },
            "tab": "roles"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let role_clears: Vec<&str> = role_res["clear_keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(role_clears.contains(&"role_program:planner"));
    assert!(role_clears.contains(&"role_duty:planner"));
    assert!(role_clears.contains(&"role_prompt:planner"));
    let auth_banners = serde_json::to_string(&role_res["tree"]["banners"]).unwrap();
    assert!(auth_banners.contains("\"key\":\"banner_saved\""));
    assert!(auth_banners.contains("\"key\":\"btn_dismiss_saved\""));
    assert!(auth_banners.contains("\"write_gated\":true"));

    // Unauthenticated D3=2 viewer must NOT receive banner_saved / btn_dismiss_saved
    let (st, unauth_roles) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=roles&viewport=wide",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let unauth_banners = serde_json::to_string(&unauth_roles["banners"]).unwrap();
    assert!(!unauth_banners.contains("banner_saved"));
    assert!(!unauth_banners.contains("btn_dismiss_saved"));

    // P1 #3: save_baton, save_programs, save_intro return clear_keys
    let (st, baton_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_baton",
            "fields": { "baton_retry": "15", "baton_fbh": "2" },
            "tab": "baton"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let baton_clears: Vec<&str> = baton_res["clear_keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(baton_clears.contains(&"baton_retry"));
    assert!(baton_clears.contains(&"baton_fbh"));
    assert!(baton_clears.contains(&"baton_tpl"));

    let (st, prog_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_programs",
            "fields": {},
            "tab": "programs"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        prog_res["clear_keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap_or("").starts_with("prog_cmd:"))
    );

    let (st, intro_get) = send_json(&app, Method::GET, "/api/v1/policy/intro", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let intro_text = intro_get["content"].as_str().unwrap().to_string();
    let (st, intro_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_intro",
            "fields": { "policy_intro_content": format!("{intro_text}\n# p1-sync-check\n") },
            "tab": "security"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(intro_res["clear_keys"], json!(["policy_intro_content"]));

    // P1 #4 + Round 2 P1: sync_apply directly reflects 0 drift in apply_res.tree (no dry-run needed);
    // subsequent policy edit invalidates last_sync_report so GET /api/v1/ui/tree?tab=sync runs SyncMode::Check.
    let (st, apply_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({ "action": "sync_apply", "tab": "sync" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let applied_hdr = serde_json::to_string(&apply_res["tree"]["header"]).unwrap();
    assert!(
        !applied_hdr.contains("드리프트"),
        "apply_res.tree must not retain stale pre-apply drift: {applied_hdr}"
    );
    assert!(
        !applied_hdr.contains("SQLite WAL") && !applied_hdr.contains("호스트 전용"),
        "wide header must omit status boilerplate: {applied_hdr}"
    );

    // Mutate role prompt (synced to herdr rolesDir) -> must invalidate last_sync_report
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "save_role",
            "payload": { "key": "planner" },
            "fields": {
                "role_prompt:planner": "# Planner prompt updated for drift test\n"
            },
            "tab": "roles"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Now open tab=sync without clicking dry-run -> must automatically run SyncMode::Check and report drift!
    let (st, sync_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=sync&viewport=wide",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sync_hdr = serde_json::to_string(&sync_tree["header"]).unwrap();
    assert!(
        sync_hdr.contains("드리프트"),
        "expected fresh drift count after policy edit invalidated last_sync_report, got: {sync_hdr}"
    );

    // P2 markers in console.html (open_url protocol allowlist, refresh clears localInputs, error re-render)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("parsed.protocol !== 'http:' && parsed.protocol !== 'https:'"));
    assert!(html.contains("if (rawV !== '$value') S.localInputs.delete(k)"));
    assert!(html.contains("S.localInputs.clear()"));
    assert!(html.contains("S.sseState === 'connecting'"));
    assert!(html.contains("id=\"offline-banner\" role=\"alert\""));
    assert!(html.contains("id=\"toast-banner\" role=\"status\" aria-live=\"polite\""));
    assert!(html.contains("tr.tabIndex = 0;"));
    assert!(html.contains("nav-admin"));
    assert!(html.contains("관리 · 설정"));
}

#[tokio::test]
async fn hub_api_mock005_v3_issues_sdui_and_css_parity() {
    let tok = "mock005-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    // 1. Verify /console embeds verbatim MOCK-005 v3 CSS & 1:1 markup hooks
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for needle in [
        ".ix-card",
        ".ix-hd",
        ".ix-l1",
        ".sg",
        ".tl",
        ".tl .nd",
        ".tl-pb",
        ".tl-par",
        "@container (min-width:520px)",
        ".ox-td",
        ".ox-live",
        ".ox-stp",
        ".ox-sl",
        ".ix-swim",
        "renderMock005Node",
    ] {
        assert!(html.contains(needle), "console.html missing MOCK-005 v3 rule/hook `{needle}`");
    }

    // 2. Seed agent + issue with done fold, parallel errored/asking todos, sub-steps, remaining todo, open question
    for uri in ["herdr://wsl/t201", "herdr://wsl/t203", "herdr://wsl/t204", "herdr://wsl/t205"] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/agents",
            Some(tok),
            Some(json!({
                "uri": uri,
                "role": "worker-high",
                "status": "working",
                "project": "/path/to/o-mode-core"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({
            "id": 201,
            "title": "o-mode-core MOCK-005 v3 parity issue",
            "by": "herdr://wsl/t201"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 4 done todos -> triggers fold (>3 on wide)
    for idx in 1..=4 {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/201/todos",
            Some(tok),
            Some(json!({
                "text": format!("Done task {idx}"),
                "state": "done",
                "agent": "herdr://wsl/t201",
                "phase": format!("단계{idx}"),
                "summary": format!("Summary {idx}"),
                "evidence": { "commit": format!("abc000{idx}"), "tests": "cargo test PASS 10/10" }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Active #5: errored with sub-steps + raw command that must NOT leak
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/201/todos",
        Some(tok),
        Some(json!({
            "text": "Errored parallel worker task",
            "state": "doing",
            "agent": "herdr://wsl/t201",
            "phase": "리뷰 반영",
            "progress_note": "Run secret-cli --token xyz",
            "steps": [
                { "id": "s1", "text": "스텝 1", "done": true, "at": "2026-12-08T08:00:00Z" },
                { "id": "s2", "text": "스텝 2", "done": false, "at": "2026-12-08T08:05:00Z" }
            ],
            "evidence": {
                "worktree": "/path/to/201-retry",
                "files_changed": 3,
                "error_reason": "StopFailure: rate_limit",
                "last_tool": "Bash secret-tool --dump"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Active #6: ask state linked to open question
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/201/todos",
        Some(tok),
        Some(json!({
            "text": "Waiting for user answer",
            "state": "ask",
            "agent": "herdr://wsl/t201",
            "phase": "사용자 확인"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, q_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "승인 범위 확인",
            "from": "herdr://wsl/t201",
            "issue": 201,
            "todo": 6,
            "opts": ["승인", "수정"],
            "rec": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_created["id"].as_i64().unwrap();

    // Remaining #7
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/201/todos",
        Some(tok),
        Some(json!({
            "text": "Deploy after review",
            "state": "todo",
            "agent": "herdr://wsl/t201",
            "phase": "배포"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Active #8: healthy TODO with text over 70 chars (MOCK-007: shown in full, heartbeat text, no status box)
    let long_text = "Long healthy task text that is clearly longer than seventy characters so the old clamp would cut it";
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/201/todos",
        Some(tok),
        Some(json!({ "text": long_text, "state": "doing", "agent": "herdr://wsl/t202" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Active #9 stalled, #10 idle (unreported), #11 errored without error_reason
    for (text, liv, ag) in [
        ("Stalled task", "stalled", "herdr://wsl/t203"),
        ("Idle task", "unreported_idle", "herdr://wsl/t204"),
        ("Errored no reason", "errored", "herdr://wsl/t205"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/201/todos",
            Some(tok),
            Some(json!({ "text": text, "state": "doing", "agent": ag, "liveness": liv })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // 3. Wide Kanban (default board) emits unified .ix-swim 3-col grid + project dedup
    let (st, kanban_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=issues&viewport=wide",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let kanban_s = serde_json::to_string(&kanban_tree["body"]).unwrap();
    assert!(kanban_s.contains("\"key\":\"ix_swim\""), "wide board must emit unified ix_swim grid");
    assert!(kanban_s.contains("\"columns\":3"), "ix_swim must keep columns=3");
    assert!(kanban_s.contains("\"key\":\"swim_sh:att\""), "ix_swim must emit sticky column headers");
    assert!(kanban_s.contains("\"key\":\"swim_lh:o-mode-core\""), "ix_swim must emit project lane header");
    assert!(kanban_s.contains("\"key\":\"swim_cell:o-mode-core:att\""), "ix_swim must emit cell containers");

    // 4. Expanded issue (errored auto-opens) emits .sg, .tl, .tl_done_fold, .tl_pb, .tl_par, .ox_live, .step, Korean warnings + CTAs, and NO raw command leak
    assert!(kanban_s.contains("\"key\":\"sg\""), "expanded card must emit dynamic stage strip sg");
    assert!(kanban_s.contains("\"key\":\"tl\""), "expanded card must emit chronological timeline tl");
    assert!(kanban_s.contains("\"key\":\"tl_done_fold:201\""), "expected >3 done fold key");
    assert!(kanban_s.contains("\"key\":\"tl_pb:201\""), "expected parallel execution box tl_pb");
    assert!(kanban_s.contains("\"key\":\"tl_par:201\""), "expected parallel fork rail tl_par");
    assert!(kanban_s.contains("\"key\":\"ox_live\""), "expected flat ox_live strip");
    assert!(kanban_s.contains("\"key\":\"step:201:5:1/2\""), "expected sub-steps collapsible with done/total");
    assert!(kanban_s.contains("\"key\":\"tl_rem_hd:201\""), "expected remaining header in timeline");
    assert!(kanban_s.contains("\"key\":\"tl_todo:201:7\""), "expected individual remaining node in timeline");
    assert!(kanban_s.contains("터미널 열기"), "errored TODO must include 터미널 열기 CTA");
    assert!(kanban_s.contains(&format!("질문 열기 · Q{qid}")), "ask TODO must include 질문 열기 · Qn CTA");
    assert!(kanban_s.contains("단계에서 멈췄습니다"), "errored TODO must show Korean stop message");
    assert!(kanban_s.contains("\"key\":\"ox_lt\""), "problem box must emit bold title ox_lt");
    assert!(kanban_s.contains(long_text), "long TODO text must render in full");
    assert!(kanban_s.contains("\"key\":\"ox_hb\""), "healthy active TODO must emit ox_hb heartbeat text");
    assert!(kanban_s.contains("분째 새 소식이 없습니다"), "stalled TODO must show stl title");
    assert!(!kanban_s.contains("보고 없이 끝"), "unreported_idle must not surface in the UI (#152)");
    assert!(kanban_s.contains("터미널에서 오류 내용을 확인해 주세요."), "err without error_reason must use Korean fallback");
    assert!(!kanban_s.contains("Todo marked errored"), "raw English alert reason must not leak");
    assert!(kanban_s.contains("\"key\":\"ox_hb\""), "healthy act TODO keeps ox_hb");
    for gone in ["ox_lk", "ix_wt", "ox_hp:act", "ix_warn", "ox_wtxt"] {
        assert!(!kanban_s.contains(&format!("\"key\":\"{gone}")), "MOCK-007 removed node {gone}");
    }
    assert!(!kanban_s.contains("secret-cli"), "must never leak progress_note raw command");
    assert!(!kanban_s.contains("secret-tool"), "must never leak evidence.last_tool raw command");

    // 5. Compact list view uses MOCK-006 v3 m6_grp:att + m6_ic_att and preserves timeline when expanded
    let list_state = "%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22full%22%7D";
    let (st, list_tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=compact&state={list_state}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let list_s = serde_json::to_string(&list_tree["body"]).unwrap();
    assert!(list_s.contains("\"key\":\"m6_grp:att\""), "expected MOCK-006 attention group m6_grp:att");
    assert!(list_s.contains("\"key\":\"m6_ic_att:201:err\""), "expected MOCK-006 attention card m6_ic_att:201:err");
    assert!(list_s.contains("\"key\":\"tl\""), "expanded MOCK-006 card must preserve MOCK-005 timeline");
}

#[tokio::test]
async fn hub_api_legitimate_wait_is_not_unreported_idle() {
    let tok = "wait149-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    for payload in [
        json!({ "uri": "herdr://t101", "role": "root", "status": "active" }),
        // lead waits on an agent (evidence.waiting)
        json!({ "uri": "herdr://wsl/w1", "role": "lead", "status": "done" }),
        // lead waits on an active child (no evidence)
        json!({ "uri": "herdr://wsl/w2", "role": "lead", "status": "done" }),
        json!({ "uri": "herdr://wsl/w2c", "role": "worker-mid", "status": "working",
               "parent_uri": "herdr://wsl/w2" }),
        // lead waits on a background job
        json!({ "uri": "herdr://wsl/w3", "role": "lead", "status": "done" }),
        // done, no evidence, no child: still idle
        json!({ "uri": "herdr://wsl/w4", "role": "lead", "status": "done" }),
        // exited with waiting evidence: still idle
        json!({ "uri": "herdr://wsl/w5", "role": "lead", "status": "exited" }),
        // done, child already finished: still idle
        json!({ "uri": "herdr://wsl/w6", "role": "lead", "status": "done" }),
        json!({ "uri": "herdr://wsl/w6c", "role": "worker-mid", "status": "idle",
               "parent_uri": "herdr://wsl/w6" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let old_hb = "2020-01-01T00:00:00.000Z";
    let cases = [
        ("w1", json!({ "waiting": "agent" }), None),
        ("w2", Value::Null, Some(old_hb)),
        ("w3", json!({ "waiting": "bg" }), None),
        ("w4", Value::Null, None),
        ("w5", json!({ "waiting": "agent" }), None),
        ("w6", Value::Null, Some(old_hb)),
        ("missing", json!({ "waiting": "agent" }), None),
    ];
    let mut ids = Vec::new();
    for (name, evidence, hb) in &cases {
        let mut todo = json!({
            "n": 1, "text": format!("wait case {name}"),
            "agent": format!("herdr://wsl/{name}"), "state": "doing"
        });
        if !evidence.is_null() {
            todo["evidence"] = evidence.clone();
        }
        if let Some(hb) = hb {
            todo["last_heartbeat"] = json!(hb);
        }
        let (st, iss) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "title": format!("wait {name}"), "by": "herdr://t101", "todos": [todo] })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        ids.push(iss["id"].as_i64().unwrap());
    }

    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let liveness_of = |id: i64| -> String {
        tr["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"].as_i64() == Some(id))
            .unwrap()["working"][0]["liveness"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // Legitimate waits stay active (including stale heartbeat with active child).
    assert_eq!(liveness_of(ids[0]), "active", "done + waiting=agent");
    assert_eq!(liveness_of(ids[1]), "active", "done + active child, stale heartbeat");
    assert_eq!(liveness_of(ids[2]), "active", "done + waiting=bg");
    // Everything else is still reported.
    assert_eq!(liveness_of(ids[3]), "unreported_idle", "done, no evidence, no child");
    assert_eq!(liveness_of(ids[4]), "unreported_idle", "exited + waiting=agent");
    assert_eq!(liveness_of(ids[5]), "unreported_idle", "done + idle child");
    assert_eq!(liveness_of(ids[6]), "unreported_idle", "missing agent + waiting=agent");

    let idle_ids: Vec<i64> = tr["unreported_idle_todos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["issue_id"].as_i64().unwrap())
        .collect();
    assert_eq!(idle_ids, ids[3..].to_vec());
    assert_eq!(tr["stalled_todos"].as_array().unwrap().len(), 0);

    // #152: unreported_idle is machine-handled. It never enters `확인 필요`, never raises the
    // issues-tab badge, and never prints `보고 없이 끝남`; the issues stay in `진행`.
    let (st, tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=issues&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tree_s = serde_json::to_string(&tree).unwrap();
    assert!(!tree_s.contains("보고 없이 끝"), "unreported_idle text must not appear in UI tree");
    for id in &ids {
        assert!(!tree_s.contains(&format!("m6_ic_att:{id}:")), "issue {id} must not need attention");
        assert!(tree_s.contains(&format!("m6_ic_run:{id}")), "issue {id} must stay in 진행");
    }
    let tabs = tree["tabs"].as_array().unwrap();
    assert_eq!(tabs[0]["id"], "issues");
    assert!(tabs[0]["badge"].is_null(), "unreported_idle must not raise issues badge: {:?}", tabs[0]);

    // Relations tab: idle agents are not flagged `확인 필요`.
    let (st, agents) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=agents&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let agents_s = serde_json::to_string(&agents["body"]).unwrap();
    let att_at = agents_s.find("\"key\":\"m6_agf:att\"").expect("m6_agf:att present");
    assert!(
        agents_s[att_at..].contains("\"badge\":\"0\""),
        "relations 확인 필요 badge must be 0"
    );
}

#[tokio::test]
async fn hub_api_stop_hook_idle_overridden_by_active_child_and_waiting_evidence() {
    let tok = "stop149-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    for payload in [
        json!({ "uri": "herdr://wsl/s1", "role": "lead", "status": "working" }),
        json!({ "uri": "herdr://wsl/s1c", "role": "worker-mid", "status": "working",
               "parent_uri": "herdr://wsl/s1" }),
        json!({ "uri": "herdr://wsl/s2", "role": "lead", "status": "working" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let mut ids = Vec::new();
    for (name, evidence) in [("s1", Value::Null), ("s2", json!({ "waiting": "agent" }))] {
        let mut todo = json!({
            "n": 1, "text": format!("stop case {name}"),
            "agent": format!("herdr://wsl/{name}"), "state": "doing"
        });
        if !evidence.is_null() {
            todo["evidence"] = evidence;
        }
        let (st, iss) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "title": format!("stop {name}"), "todos": [todo] })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        ids.push(iss["id"].as_i64().unwrap());
    }

    // Stop hook: s1 (child only) is forced to unreported_idle; s2 (waiting evidence) keeps liveness.
    for name in ["s1", "s2"] {
        let (st, r) = send_json(
            &app,
            Method::POST,
            "/api/v1/hooks/ingest",
            Some(tok),
            Some(json!({ "event": "Stop", "cli": "claude", "agent_uri": format!("herdr://wsl/{name}") })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if name == "s1" {
            assert_eq!(r["liveness"], "unreported_idle", "hook result for {name}");
        } else {
            assert_ne!(r["liveness"], "unreported_idle", "hook result for {name}");
        }
    }

    // Tracking: stale stored unreported_idle + live lead + active child -> active.
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    for i in 0..2 {
        assert_eq!(tr["issues"][i]["working"][0]["liveness"], "active", "issue index {i}");
    }
    assert_eq!(tr["unreported_idle_todos"].as_array().unwrap().len(), 0);
    assert_eq!(tr["stalled_todos"].as_array().unwrap().len(), 0);

    // Child finishes -> s1 is reported again.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(tok),
        Some(json!({ "uri": "herdr://wsl/s1c", "status": "done", "parent_uri": "herdr://wsl/s1" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let idle = tr["unreported_idle_todos"].as_array().unwrap();
    assert_eq!(idle.len(), 1);
    assert_eq!(idle[0]["issue_id"].as_i64().unwrap(), ids[0]);
}

#[tokio::test]
async fn hub_api_session_end_marks_waiting_lead_unreported_idle() {
    let tok = "end149-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    for payload in [
        json!({ "uri": "herdr://wsl/e1", "role": "lead", "status": "working" }),
        json!({ "uri": "herdr://wsl/e1c", "role": "worker-mid", "status": "working",
               "parent_uri": "herdr://wsl/e1" }),
        json!({ "uri": "herdr://wsl/e2", "role": "lead", "status": "working" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }
    for (name, evidence) in [("e1", Value::Null), ("e2", json!({ "waiting": "agent" }))] {
        let mut todo = json!({
            "n": 1, "text": format!("end case {name}"),
            "agent": format!("herdr://wsl/{name}"), "state": "doing"
        });
        if !evidence.is_null() {
            todo["evidence"] = evidence;
        }
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "title": format!("end {name}"), "todos": [todo] })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // SessionEnd: the session is gone, so an active child or waiting evidence cannot excuse it.
    for name in ["e1", "e2"] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/hooks/ingest",
            Some(tok),
            Some(json!({ "event": "SessionEnd", "cli": "claude", "agent_uri": format!("herdr://wsl/{name}") })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    for i in 0..2 {
        assert_eq!(tr["issues"][i]["working"][0]["liveness"], "unreported_idle", "issue index {i}");
    }
    assert_eq!(tr["unreported_idle_todos"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn hub_api_active_child_ignores_cross_runtime_and_self_parent() {
    let tok = "xrt149-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    for payload in [
        // herdr lead, idle; its only "child" is a paseo agent whose parent is paseo://wsl/x1
        json!({ "uri": "herdr://wsl/x1", "role": "lead", "status": "done" }),
        json!({ "uri": "paseo://wsl/x1c", "role": "worker-mid", "status": "working",
               "parent_uri": "paseo://wsl/x1" }),
        // working agent that names itself as parent, with a stale heartbeat
        json!({ "uri": "herdr://wsl/x2", "role": "lead", "status": "working",
               "parent_uri": "herdr://wsl/x2" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(payload)).await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let old_hb = "2020-01-01T00:00:00.000Z";
    let mut ids = Vec::new();
    for name in ["x1", "x2"] {
        let (st, iss) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "title": format!("xrt {name}"), "todos": [{
                "n": 1, "text": format!("xrt case {name}"),
                "agent": format!("herdr://wsl/{name}"), "state": "doing", "last_heartbeat": old_hb
            }] })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        ids.push(iss["id"].as_i64().unwrap());
    }

    let (st, tr) = send_json(&app, Method::GET, "/api/v1/tracking?stale_sec=300", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let liveness_of = |id: i64| -> String {
        tr["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"].as_i64() == Some(id))
            .unwrap()["working"][0]["liveness"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(liveness_of(ids[0]), "unreported_idle", "paseo child must not excuse herdr parent");
    assert_eq!(liveness_of(ids[1]), "stalled", "self-parent must not count as active child");
}

#[tokio::test]
async fn hub_api_doc_link_chips_use_short_label_and_preserve_full_path() {
    fn collect_open_url_buttons<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        if let Some(obj) = v.as_object() {
            if obj.get("type").and_then(Value::as_str) == Some("button")
                && obj
                    .get("action")
                    .and_then(|a| a.get("name"))
                    .and_then(Value::as_str)
                    == Some("open_url")
            {
                out.push(v);
            }
            for child in obj.values() {
                collect_open_url_buttons(child, out);
            }
        } else if let Some(arr) = v.as_array() {
            for item in arr {
                collect_open_url_buttons(item, out);
            }
        }
    }

    let tok = "doc-chip-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    let mock_path = "C:/Users/<user>/docs/o-mode/mockups/MOCK-006-sidebar-4tabs-dev-ux.html";
    let custom_path = "/path/to/scratchpad/메시지-나무-설명.html";

    for (id, path, html) in [
        ("MOCK-006", mock_path, "<!doctype html><html><body><h1>MOCK-006 OK</h1></body></html>"),
        ("DOC-KR", custom_path, "<!doctype html><html><body><h1>KR DOC OK</h1></body></html>"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/docs/content",
            Some(tok),
            Some(json!({
                "id": id,
                "path": path,
                "kind": "mockup",
                "title": format!("Test {id}"),
                "html_content": html
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // Seed two open questions with full paths (standard ID + Korean custom filename)
    for (text, doc) in [
        ("MOCK-006 확인 요청", mock_path),
        ("한국어 문서 확인 요청", custom_path),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/questions",
            Some(tok),
            Some(json!({
                "text": text,
                "from": "herdr://wsl/t159",
                "issue": 137,
                "todo": 1,
                "doc": doc,
                "opts": ["승인", "수정"],
                "rec": 1
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Seed issue + todos with evidence.doc full paths
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({
            "id": 137,
            "title": "o-mode-core doc chip bugfix",
            "by": "herdr://wsl/t159"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    for (text, doc, ag) in [
        ("Standard mockup evidence", mock_path, "herdr://wsl/t159"),
        ("Korean doc evidence", custom_path, "herdr://wsl/t160"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/137/todos",
            Some(tok),
            Some(json!({
                "text": text,
                "state": "doing",
                "agent": ag,
                "evidence": { "doc": doc }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // 1. Questions tab: chip buttons "{label} 열기 ↗", NOT link variant and NOT full path text
    let (st, qs_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=questions&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut q_btns = Vec::new();
    collect_open_url_buttons(&qs_tree["body"], &mut q_btns);
    assert_eq!(q_btns.len(), 2, "expected 2 doc chip buttons on questions tab");

    for (expected_label, expected_id, expected_path, expected_body_marker) in [
        ("MOCK-006 ↗", "MOCK-006", mock_path, "MOCK-006 OK"),
        ("메시지-나무-설명 ↗", "메시지-나무-설명", custom_path, "KR DOC OK"),
    ] {
        let btn = q_btns
            .iter()
            .find(|b| b["action"]["payload"]["path"].as_str() == Some(expected_path))
            .unwrap_or_else(|| panic!("missing question doc button for {expected_path}"));
        assert_eq!(btn["variant"].as_str(), Some("chip"));
        assert_eq!(btn["size"].as_str(), Some("sm"));
        assert_eq!(btn["tone"].as_str(), Some("info"));
        assert_eq!(btn["label"].as_str(), Some(expected_label));
        assert_eq!(btn["action"]["payload"]["doc_id"].as_str(), Some(expected_id));

        // Verify /doc?p=... actually resolves with full path
        let url = btn["action"]["payload"]["url"].as_str().unwrap();
        assert!(url.starts_with("/doc?p="), "unexpected doc url: {url}");
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(url)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "doc url must resolve: {url}");
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains(expected_body_marker));
    }

    // 2. Issues tab: concise "{label} ↗" on ox_ev:doc chips with full path preserved
    let iss_state = "%7B%22issue_density%22%3A%22full%22%2C%22issue_layout%22%3A%22list%22%7D";
    let (st, iss_tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=compact&state={iss_state}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut i_btns = Vec::new();
    collect_open_url_buttons(&iss_tree["body"], &mut i_btns);
    assert_eq!(i_btns.len(), 2, "expected 2 ox_ev:doc chip buttons on issues tab");

    for (expected_label, expected_id, expected_path) in [
        ("MOCK-006 ↗", "MOCK-006", mock_path),
        ("메시지-나무-설명 ↗", "메시지-나무-설명", custom_path),
    ] {
        let btn = i_btns
            .iter()
            .find(|b| b["action"]["payload"]["path"].as_str() == Some(expected_path))
            .unwrap_or_else(|| panic!("missing issue evidence doc button for {expected_path}"));
        assert_eq!(btn["key"].as_str(), Some("ox_ev:doc"));
        assert_eq!(btn["variant"].as_str(), Some("chip"));
        assert_eq!(btn["size"].as_str(), Some("sm"));
        assert_eq!(btn["tone"].as_str(), Some("info"));
        assert_eq!(btn["label"].as_str(), Some(expected_label));
        assert_eq!(btn["action"]["payload"]["doc_id"].as_str(), Some(expected_id));
        let url = btn["action"]["payload"]["url"].as_str().unwrap();
        assert!(url.starts_with("/doc?p="));
    }
}

#[tokio::test]
async fn hub_api_doc_answer_auto_resolves_questions_and_prevents_double_delivery() {
    let tok = "doc-answer-auto-resolve-tok";
    let (_tmp, app) = test_app(Some(tok)).await;

    // 1. Seed two docs with the same doc_id in different repos (cross-repo collision guard)
    let doc_a_path = "C:/Users/<user>/docs/o-mode/mockups/MOCK-006-sidebar.html";
    let doc_b_path = "/path/to/other-repo/docs/o-mode/mockups/MOCK-006-other.html";
    for (path, owner) in [(doc_a_path, "herdr://t11t"), (doc_b_path, "herdr://wsl/t200")] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/docs",
            Some(tok),
            Some(json!({
                "id": "MOCK-006",
                "path": path,
                "kind": "mockup",
                "title": "Mock 6",
                "owner": owner,
                "html_content": "<!doctype html><html><body><div class=\"dn\"><span class=\"dn-send\"></span><span class=\"dn-msg\"></span></div></body></html>"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Verify GET /doc injects resolved_questions feedback script
    let doc_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/doc?p=C%3A%2FUsers%2F%3Cuser%3E%2Fdocs%2Fo-mode%2Fmockups%2FMOCK-006-sidebar.html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(doc_resp.status(), StatusCode::OK);
    let doc_html = String::from_utf8(
        axum::body::to_bytes(doc_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(doc_html.contains("resolved_questions"));

    // Create issue + TODO in state='ask' linked to Q_grouped
    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({
            "title": "Doc answer auto-resolve test issue",
            "todos": [{ "n": 1, "text": "Wait for MOCK-006 approval", "agent": "herdr://t11t", "state": "ask" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let issue_id = iss["id"].as_i64().unwrap();

    // Grouped question for doc_a (using Windows lowercase + backslash path to verify normalization)
    let (st, q_grouped) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "[MOCK-006] Review D1 and D2",
            "from": "herdr://t11t",
            "issue": issue_id,
            "todo": 1,
            "doc": r"c:\users\<user>\docs\o-mode\mockups\MOCK-006-sidebar.html",
            "docs": [r"c:\users\<user>\docs\o-mode\mockups\MOCK-006-sidebar.html"],
            "parts": [
                { "key": "D1", "text": "Layout", "opts": ["1안 — 간략", "2안 — 상세"], "rec": 1 },
                { "key": "D2", "text": "Theme", "opts": ["1안 — 다크", "2안 — 라이트"], "rec": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let q_grouped_id = q_grouped["id"].as_i64().unwrap();

    // Cross-repo question with SAME doc_id (MOCK-006) but different path
    let (st, q_other) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "[MOCK-006] Other repo D1 and D2",
            "from": "herdr://wsl/t200",
            "doc": doc_b_path,
            "docs": [doc_b_path],
            "parts": [
                { "key": "D1", "text": "Other D1", "opts": ["A", "B"], "rec": 1 },
                { "key": "D2", "text": "Other D2", "opts": ["C", "D"], "rec": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let q_other_id = q_other["id"].as_i64().unwrap();

    // 2. Partial answer (only D1, missing D2) must NOT close grouped question
    let (st, partial_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some(tok),
        Some(json!({
            "path": doc_a_path,
            "doc_id": "MOCK-006",
            "text": "[o-mode MOCK-006] 답변\nD1: 1 (1안 — 간략)",
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(partial_res["resolved_questions"], json!([]));
    let (_, q_check) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_grouped_id}"), None, None).await;
    assert_eq!(q_check["status"], "open");

    // 3. Open SSE stream before complete answer
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_task = tokio::spawn(read_sse_until(
        sse_resp.into_body(),
        |buf| buf.contains("event: doc.answered") && buf.contains("event: question.answered"),
        2000,
    ));
    tokio::time::sleep(Duration::from_millis(25)).await;

    let complete_text = "[o-mode MOCK-006] 답변\nD1: 1 (1안 — 간략)\nD2: 기타 — 커스텀 테마\n추가 지시: 폰트 크게";
    let (st, full_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some(tok),
        Some(json!({
            "path": doc_a_path,
            "doc_id": "MOCK-006",
            "text": complete_text,
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(full_res["ok"], true);
    assert_eq!(full_res["deduplicated"], false);
    assert_eq!(full_res["resolved_questions"], json!([q_grouped_id]));
    let first_at = full_res["at"].as_str().unwrap().to_string();

    // Verify Q_grouped is answered with internal target, Q_other stays open, TODO moved ask -> doing
    let (_, q_after) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_grouped_id}"), None, None).await;
    assert_eq!(q_after["status"], "answered");
    assert_eq!(q_after["answer"]["to"], "직접 답변 (전달 안 함)");
    assert_eq!(q_after["answer"]["via"], "doc_answer");
    assert_eq!(q_after["answer"]["note"], "폰트 크게");
    assert_eq!(q_after["answer"]["parts"][0]["choice"], 1);
    assert_eq!(q_after["answer"]["parts"][1]["text"], "커스텀 테마");

    let (_, q_other_after) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_other_id}"), None, None).await;
    assert_eq!(q_other_after["status"], "open", "cross-repo same doc_id question must not close");

    let (_, iss_after) = send_json(&app, Method::GET, &format!("/api/v1/issues/{issue_id}"), None, None).await;
    assert_eq!(iss_after["todos"][0]["state"], "doing");

    // Verify SSE payloads prevent double delivery
    let sse_text = sse_task.await.unwrap();
    assert!(sse_text.contains("event: doc.answered"), "SSE: {sse_text}");
    assert!(sse_text.contains("\"to\":\"herdr://t11t\""), "SSE: {sse_text}");
    assert!(sse_text.contains("event: question.answered"), "SSE: {sse_text}");
    assert!(sse_text.contains("\"to\":\"직접 답변 (전달 안 함)\""), "SSE: {sse_text}");
    assert!(sse_text.contains("\"skip_delivery\":true"), "SSE: {sse_text}");
    assert!(sse_text.contains("\"via\":\"doc_answer\""), "SSE: {sse_text}");

    // 4. Rapid duplicate (<5s identical text) and explicit-at replay must NOT emit another doc.answered
    let (_, ev_before) = send_json(&app, Method::GET, "/api/v1/events?kind=doc.answered&limit=50", None, None).await;
    let doc_ev_count_before = ev_before["items"].as_array().unwrap().len();

    let (st, dup_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some(tok),
        Some(json!({
            "path": doc_a_path,
            "doc_id": "MOCK-006",
            "text": complete_text,
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(dup_res["deduplicated"], true);
    assert_eq!(dup_res["resolved_questions"], json!([]));

    // Explicit `at` replay via /api/v1/docs/{encoded_path}/answers
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/C%3A%2FUsers%2F%3Cuser%3E%2Fdocs%2Fo-mode%2Fmockups%2FMOCK-006-sidebar.html/answers",
        Some(tok),
        Some(json!({
            "path": doc_a_path,
            "to": "herdr://t11t",
            "text": complete_text,
            "by": "doc-viewer",
            "at": first_at
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, ev_after) = send_json(&app, Method::GET, "/api/v1/events?kind=doc.answered&limit=50", None, None).await;
    assert_eq!(
        ev_after["items"].as_array().unwrap().len(),
        doc_ev_count_before,
        "duplicate and replay submissions must not emit duplicate doc.answered events"
    );

    // 5. WSL UNC vs Linux path equivalence + sibling Dn safety + general --doc closure
    let dec_path = "/path/to/repo/docs/o-mode/decisions/DEC-002-mode.html";
    let dec_unc = "//wsl.localhost/Ubuntu-24.04/path/to/repo/docs/o-mode/decisions/DEC-002-mode.html";
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        Some(tok),
        Some(json!({ "id": "DEC-002", "path": dec_path, "kind": "decision", "title": "Mode", "owner": "herdr://wsl/t15c" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, q_d1) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({ "text": "[DEC-002 D1] Pick first", "from": "herdr://wsl/t15c", "doc": dec_unc, "opts": ["Alpha", "Beta"] })),
    )
    .await;
    let q_d1_id = q_d1["id"].as_i64().unwrap();

    let (_, q_d2) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({ "text": "[DEC-002 D2] Pick second", "from": "herdr://wsl/t15c", "doc": dec_unc, "opts": ["Gamma", "Delta"] })),
    )
    .await;
    let q_d2_id = q_d2["id"].as_i64().unwrap();

    let (_, q_gen) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({ "text": "Review DEC-002 overall", "from": "herdr://wsl/t15c", "doc": dec_path })),
    )
    .await;
    let q_gen_id = q_gen["id"].as_i64().unwrap();

    let (st, dec_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some(tok),
        Some(json!({
            "path": dec_path,
            "doc_id": "DEC-002",
            "text": "[o-mode DEC-002] 답변\nD1: 2 (Beta)",
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(dec_res["resolved_questions"], json!([q_d1_id, q_gen_id]));

    let (_, q_d1_after) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_d1_id}"), None, None).await;
    let (_, q_d2_after) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_d2_id}"), None, None).await;
    let (_, q_gen_after) = send_json(&app, Method::GET, &format!("/api/v1/questions/{q_gen_id}"), None, None).await;
    assert_eq!(q_d1_after["status"], "answered");
    assert_eq!(q_d1_after["answer"]["choice"], 2);
    assert_eq!(q_d1_after["answer"]["to"], "직접 답변 (전달 안 함)");
    assert_eq!(q_gen_after["status"], "answered");
    assert_eq!(q_gen_after["answer"]["to"], "직접 답변 (전달 안 함)");
    assert_eq!(q_d2_after["status"], "open", "unanswered sibling Dn question must stay open");
}

#[tokio::test]
async fn hub_api_migration_v3_to_v4_backfills_acked_at_and_ack_endpoint() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("legacy_v3.db");
    let db_url = format!("sqlite://{}", db_path.display());

    // 1. Seed a legacy SQLite database prior to 0004_issue_acked_at.sql
    let opts = SqliteConnectOptions::from_str(&db_url)
        .unwrap()
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();

    sqlx::raw_sql(include_str!("../migrations/0001_initial.sql"))
        .execute(&pool)
        .await
        .unwrap();

    // Seed one historical closed issue (should be backfilled with acked_at) and one open issue (acked_at stays NULL)
    sqlx::query(
        "INSERT INTO issues (id, title, status, created_at, updated_at, closed_at) VALUES (101, 'Historical closed', 'closed', '2026-12-01T00:00:00Z', '2026-12-01T01:00:00Z', '2026-12-01T01:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO issues (id, title, status, created_at, updated_at) VALUES (102, 'Active open', 'open', '2026-12-08T00:00:00Z', '2026-12-08T00:30:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    // 2. Connect via HubDb::connect -> runs 0004_issue_acked_at.sql
    let tok = "ack-token";
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        Some(tok.to_string()),
        repo_policy_dir(),
    ));

    let (st, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["schema_version"], 4);

    // Historical closed issue was backfilled with acked_at == closed_at
    let (st, iss101) = send_json(&app, Method::GET, "/api/v1/issues/101", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(iss101["acked_at"].as_str(), Some("2026-12-01T01:00:00Z"));

    // Open issue stays unacked
    let (st, iss102) = send_json(&app, Method::GET, "/api/v1/issues/102", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(iss102["acked_at"].is_null());

    // Closing #102 via TODO settle keeps acked_at == NULL (newly finished -> 방금 끝남 · 확인 전)
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/102/todos",
        Some(tok),
        Some(json!({ "text": "Finish work", "state": "done", "summary": "Work done cleanly" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, iss102_closed) = send_json(&app, Method::GET, "/api/v1/issues/102", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(iss102_closed["status"], "closed");
    assert!(iss102_closed["acked_at"].is_null());

    // 3. POST /api/v1/issues/102/ack enforces D3 write auth (401 without token)
    let (st, _) = send_json(&app, Method::POST, "/api/v1/issues/102/ack", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. Authenticated ack sets acked_at, emits issue.ack event, and is idempotent
    let (st, acked) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/102/ack",
        Some(tok),
        Some(json!({ "actor": "human" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let first_ack = acked["acked_at"].as_str().expect("acked_at must be set").to_string();

    let (st, acked_again) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/102/ack",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(acked_again["acked_at"].as_str(), Some(first_ack.as_str()));

    let (st, evs) = send_json(&app, Method::GET, "/api/v1/events?kind=issue.ack", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let ev_arr = evs["items"].as_array().unwrap();
    assert_eq!(ev_arr.len(), 1, "expected 1 issue.ack event (idempotent second ack does not duplicate)");
    assert_eq!(ev_arr[0]["kind"], "issue.ack");
}

#[tokio::test]
async fn hub_api_mock006_v3_all_4_tabs_sdui_and_css_parity() {
    let tok = "mock006-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    // 1. Verify /console embeds MOCK-006 v3 CSS, renderMock006Node, and issue.ack SSE listener
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/console?embed=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for needle in [
        "renderMock006Node",
        ".m6-pulse",
        ".m6-drawer",
        ".m6-sh",
        ".m6-ic",
        ".m6-nc",
        ".m6-qc",
        ".m6-qtabs",
        ".m6-qtab",
        ".m6-opt",
        ".m6-rv",
        ".m6-lr",
        ".m6-health",
        ".m6-ag",
        ".m6-lg",
        ".m6-dr",
        ".m6-fold",
        ".dotn",
        "'issue.ack'",
    ] {
        assert!(html.contains(needle), "console.html missing MOCK-006 v3 hook `{needle}`");
    }

    // 2. Seed agents: root (grok), working (claude), errored (codex), finished idle non-root (claude)
    for body in [
        json!({ "uri": "herdr://wsl/t101", "role": "lead", "program": "grok", "model": "gemini-4-neon", "status": "idle", "project": "/path/to/o-mode-core" }),
        json!({ "uri": "herdr://wsl/t11t", "parent_uri": "herdr://wsl/t101", "role": "designer", "program": "claude", "model": "claude-opus-5-5", "status": "working", "project": "/path/to/o-mode-core" }),
        json!({ "uri": "herdr://wsl/t157", "parent_uri": "herdr://wsl/t101", "role": "worker-high", "program": "codex", "model": "gpt-5.3-codex", "status": "error", "project": "/path/to/o-mode-core" }),
        json!({ "uri": "herdr://wsl/t10t", "parent_uri": "herdr://wsl/t101", "role": "worker-mid", "program": "claude", "model": "claude-sonnet-5-5", "status": "idle", "project": "/path/to/o-mode-core" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(body)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // 3. Seed issues: #301 attention (ask), #302 newly finished (unacked), #303 running, #304 past (acked)
    for (id, title) in [
        (301, "SSE 재연결 확인"),
        (302, "새 완료 테스트 이슈"),
        (303, "진행 중인 작업"),
        (304, "이미 확인한 지난 이슈"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "id": id, "title": title, "by": "herdr://wsl/t101" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    // #301 ask todo
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/301/todos",
        Some(tok),
        Some(json!({ "text": "Wait human answer", "state": "ask", "agent": "herdr://wsl/t157", "phase": "검토" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    // #302 closed (unacked) with commit/tests evidence that must NOT show on m6_nc summary card
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/302/todos",
        Some(tok),
        Some(json!({
            "text": "Apply v3 layout",
            "state": "done",
            "agent": "herdr://wsl/t10t",
            "summary": "4탭 모두 400px 사이드바에 맞췄습니다",
            "evidence": { "commit": "deadbeef99", "tests": "cargo test PASS 99/99" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    // #303 running todo
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/303/todos",
        Some(tok),
        Some(json!({ "text": "Build console view", "state": "doing", "agent": "herdr://wsl/t11t", "phase": "구현" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    // #304 closed & acked
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/304/todos",
        Some(tok),
        Some(json!({ "text": "Old work", "state": "done", "summary": "과거 완료 요약" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(&app, Method::POST, "/api/v1/issues/304/ack", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);

    // 4. Seed multi-part question + open decision doc + concluded doc + RPT + 8 docs for fold
    let (st, q_multi) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "MOCK-006 v3 배치 결정",
            "from": "herdr://wsl/t157",
            "issue": 301,
            "doc": "/path/to/MOCK-006-sidebar-4tabs-dev-ux.html",
            "parts": [
                { "id": "D1", "text": "이슈 탭 구역 순서", "opts": ["확인 필요 먼저", "새 완료 먼저"], "rec": 1 },
                { "id": "D2", "text": "관계 탭 로고", "opts": ["로고 표시", "로고 숨김"], "rec": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_multi["id"].as_i64().unwrap();

    // Open review doc
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/MOCK-006-sidebar-4tabs-dev-ux.html",
            "id": "MOCK-006",
            "kind": "mockup",
            "title": "사이드 4탭 개발자 실용성",
            "state": "review",
            "open": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    // 8 extra final docs first, then RPT-302 newest so RPT-302 is in top 7 and total normal docs = 9 (>7 -> m6_doc_fold)
    for idx in 1..=8 {
        let (st, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/docs",
            Some(tok),
            Some(json!({
                "path": format!("/path/to/DEC-{idx:03}.html"),
                "id": format!("DEC-{idx:03}"),
                "kind": "decision",
                "title": format!("결정 문서 {idx}"),
                "state": "확정"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/RPT-302.html",
            "id": "RPT-302",
            "kind": "progress",
            "title": "#302 완료 보고",
            "state": "final"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 5. Verify actionable tab badges & Issues tab strict ordering (inbox -> att -> run)
    let (st, iss_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=issues&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tabs = iss_tree["tabs"].as_array().unwrap();
    assert_eq!(tabs[0]["id"], "issues");
    assert_eq!(tabs[0]["badge"], "1");
    assert_eq!(tabs[0]["badge_tone"], "bad");
    assert_eq!(tabs[0]["dot"], true);
    assert_eq!(tabs[0]["dot_tone"], "ok");
    assert_eq!(tabs[1]["id"], "questions");
    assert_eq!(tabs[1]["badge"], "1");
    assert_eq!(tabs[1]["badge_tone"], "bad");
    assert_eq!(tabs[2]["id"], "agents");
    assert!(tabs[2]["badge"].is_null(), "관계 tab must omit badge");
    assert_eq!(tabs[3]["id"], "docs");
    assert!(tabs[3]["badge"].is_null(), "문서 tab must omit pending-review badge (belongs to 질문 tab)");

    // MOCK-010: default = collapsed inbox button, no inline list, no `새 완료` pulse button.
    let iss_s = serde_json::to_string(&iss_tree["body"]).unwrap();
    assert!(iss_s.contains("\"key\":\"m6_inbox\""), "unacked closed issue must show m6_inbox");
    assert!(iss_s.contains("방금 끝남 · 1건 확인 ▸"));
    assert!(!iss_s.contains("\"key\":\"m6_grp:new\""), "inbox list hidden while collapsed");
    assert!(!iss_s.contains("\"key\":\"m6_sh:new\""));
    assert!(!iss_s.contains("m6_nc:302"));
    assert!(!iss_s.contains("m6_pf:new"), "새 완료 pulse button is gone");

    // Open inbox: inbox list (under its button) -> att -> run.
    let open_state = urlencoding_simple(&serde_json::to_string(&json!({ "issue_inbox_open": true })).unwrap());
    let (st, open_tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&viewport=compact&state={open_state}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let iss_s = serde_json::to_string(&open_tree["body"]).unwrap();
    let pos_att = iss_s.find("\"key\":\"m6_grp:att\"").expect("missing m6_grp:att");
    let pos_new = iss_s.find("\"key\":\"m6_grp:new\"").expect("missing m6_grp:new");
    let pos_run = iss_s.find("\"key\":\"m6_grp:run\"").expect("missing m6_grp:run");
    assert!(pos_new < pos_att && pos_att < pos_run, "order must be inbox -> att -> run");
    assert!(iss_s.contains("방금 끝남 · 1건 확인 ▾"));
    assert!(iss_s.contains("\"pressed\":true"));
    assert!(iss_s.contains("방금 끝남 1건 · 번호순"));
    assert!(iss_s.contains("\"key\":\"m6_ack_all\""));
    assert!(!iss_s.contains("\"key\":\"m6_grp:past\""), "past issues hidden by default");
    assert!(iss_s.contains("4탭 모두 400px 사이드바에 맞췄습니다"));
    assert!(!iss_s.contains("deadbeef99"), "D1: new-done card must not show commit hash");
    assert!(!iss_s.contains("cargo test PASS 99/99"), "D1: new-done card must not show test chip");

    // 6. Click [확인] (ack_issue UI action) -> removes green dot and moves #302 out of m6_grp:new
    let (st, ack_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "ack_issue",
            "payload": { "id": 302 },
            "tab": "issues",
            "viewport": "compact"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        ack_res["message"].as_str(),
        Some(""),
        "ack_issue must return empty message to avoid toast"
    );
    let after_tabs = ack_res["tree"]["tabs"].as_array().unwrap();
    assert!(after_tabs[0].get("dot").is_none(), "green dot must disappear after ack");
    let after_iss_s = serde_json::to_string(&ack_res["tree"]["body"]).unwrap();
    assert!(!after_iss_s.contains("\"key\":\"m6_grp:new\""));
    assert!(!after_iss_s.contains("\"key\":\"m6_inbox\""), "0 unacked -> no inbox button");
    assert!(
        ack_res["clear_keys"].as_array().unwrap().iter().any(|k| k == "issue_inbox_open"),
        "last ack must reset issue_inbox_open"
    );

    // 7. Questions tab: multi-part tabs -> review -> single batch submit -> decision log option text
    let q_state = serde_json::to_string(&json!({
        format!("qpick:{qid}:D1"): 1,
        format!("qpick:{qid}:D2"): "own",
        format!("qown:{qid}:D2"): "로고 작게 표시",
        format!("qtab:{qid}"): "__submit"
    }))
    .unwrap();
    let (st, q_review) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=questions&viewport=compact&state={}", urlencoding_simple(&q_state)),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let qr_s = serde_json::to_string(&q_review["body"]).unwrap();
    assert!(qr_s.contains(&format!("\"key\":\"m6_qtabs:{qid}\"")));
    assert!(qr_s.contains(&format!("\"key\":\"m6_qtab_sub:{qid}:ready\"")));
    assert!(qr_s.contains(&format!("\"key\":\"m6_rv:{qid}\"")));
    assert!(qr_s.contains("확인 필요 먼저"));
    assert!(qr_s.contains("기타 — 로고 작게 표시"));

    let (st, ans_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "answer_question",
            "payload": {
                "id": qid,
                "parts": { "D1": 1 },
                "part_texts": { "D2": "로고 작게 표시" }
            },
            "tab": "questions",
            "viewport": "compact",
            "state": {
                format!("qpick:{qid}:D1"): 1,
                format!("qpick:{qid}:D2"): "own",
                format!("qown:{qid}:D2"): "로고 작게 표시",
                format!("qtab:{qid}"): "__submit",
                "q_filter": "log"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let clear_keys = ans_res["clear_keys"].as_array().unwrap();
    assert!(clear_keys.iter().any(|k| k.as_str() == Some(&format!("qtab:{qid}"))));
    let q_after_tabs = ans_res["tree"]["tabs"].as_array().unwrap();
    assert!(q_after_tabs[1]["badge"].is_null(), "questions badge must omit when 0 open");
    let log_s = serde_json::to_string(&ans_res["tree"]["body"]).unwrap();
    assert!(log_s.contains("확인 필요 먼저"), "decision log must resolve option text");
    assert!(log_s.contains("기타 — 로고 작게 표시"), "decision log must preserve custom answer");
    assert!(!log_s.contains("\"text\":\"1번\""), "decision log must never show bare 1번");

    // 8. Agents tab: 1-row health strip, logos, auto-reap finished status, NO 유휴 정리 button
    let (st, ag_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=agents&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ag_s = serde_json::to_string(&ag_tree["body"]).unwrap();
    assert!(ag_s.contains("\"key\":\"m6_ag_health\""));
    assert!(ag_s.contains("\"key\":\"m6_ag_fin_pill\""));
    assert!(ag_s.contains("끝남 · 곧 닫힘"));
    assert!(ag_s.contains("\"key\":\"m6_ag:fin:claude:herdr://wsl/t10t\""));
    assert!(ag_s.contains("\"key\":\"m6_ag:att:codex:herdr://wsl/t157\""));
    assert!(!ag_s.contains("유휴 정리"), "D3: must omit 유휴 정리 button");

    // 9. Docs tab: no review queue (belongs to 질문 tab), RPT summary, green conclusion, and 7-row fold
    let (st, doc_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=docs&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let doc_s = serde_json::to_string(&doc_tree["body"]).unwrap();
    assert!(!doc_s.contains("\"key\":\"m6_doc_review\""), "docs tab must not render review queue");
    assert!(!doc_s.contains("검토 대기"), "docs tab must not show 검토 대기 heading");
    assert!(doc_s.contains("해결: 4탭 모두 400px 사이드바에 맞췄습니다"));
    assert!(doc_s.contains("\"key\":\"m6_doc_fold\""));
    assert!(doc_s.contains("이전 문서 3건 더 보기"));
}

#[tokio::test]
async fn hub_api_mock008_env_sections_filter_and_card_meta() {
    let tok = "mock008-tok";
    let (_tmp, app) = test_app(Some(tok)).await;

    for body in [
        json!({ "uri": "herdr://t1", "role": "root", "program": "claude", "model": "claude-opus-5-5", "effort": "xhigh", "status": "idle" }),
        json!({ "uri": "herdr://wsl/w1", "parent_uri": "herdr://t1", "role": "worker-mid", "program": "claude", "model": "claude-sonnet-5-5", "effort": "high", "status": "working", "meta": { "job": "worker-mid" } }),
        json!({ "uri": "herdr://wsl/w2", "parent_uri": "herdr://t1", "role": "reviewer", "program": "codex", "model": "gpt-6.2-sol", "status": "working" }),
        json!({ "uri": "paseo://wsl/p1", "role": "worker-high", "program": "grok", "model": "gemini-4-neon-high", "status": "idle", "meta": { "keep": true } }),
        json!({ "uri": "paseo://wsl/p2", "role": "planner", "program": "claude", "status": "idle" }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(body)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let tree = |state: Value| {
        let app = app.clone();
        async move {
            let (st, t) = send_json(
                &app,
                Method::GET,
                &format!(
                    "/api/v1/ui/tree?tab=agents&viewport=compact&state={}",
                    urlencoding_simple(&state.to_string())
                ),
                Some(tok),
                None,
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            t["body"].clone()
        }
    };
    fn find<'a>(n: &'a Value, key: &str) -> Option<&'a Value> {
        if n["key"].as_str() == Some(key) {
            return Some(n);
        }
        ["children", "header_extra"]
            .iter()
            .filter_map(|f| n[*f].as_array())
            .flatten()
            .find_map(|c| find(c, key))
    }

    // All environments: chips, both sections, grid wrapper.
    let all = tree(json!({})).await;
    let env = find(&all, "m6_ag_env").expect("m6_ag_env");
    assert!(find(&all, "m6_ag_tools").is_some());
    assert_eq!(env["wrap"], true);
    for (k, n, pressed) in [("all", "5", true), ("herdr", "3", false), ("paseo", "2", false)] {
        let chip = find(env, &format!("m6_agenv:{k}")).unwrap_or_else(|| panic!("chip {k}"));
        assert_eq!(chip["badge"], n, "chip {k} count");
        assert_eq!(chip["pressed"].as_bool().unwrap_or(false), pressed, "chip {k} pressed");
        assert_eq!(chip["action"]["set"]["agent_env"], k, "chip {k} sets agent_env");
    }
    assert!(find(&all, "m6_env_grid").is_some());
    let herdr_sec = find(&all, "envsec:herdr").expect("envsec:herdr");
    let paseo_sec = find(&all, "envsec:paseo").expect("envsec:paseo");
    assert_eq!(herdr_sec["title"], "개발환경");
    assert_eq!(herdr_sec["badge"], "3명");
    assert_eq!(find(herdr_sec, "m6_rt:herdr").unwrap()["color"], "#62bdec");
    assert_eq!(find(paseo_sec, "m6_rt:paseo").unwrap()["color"], "#bba2f5");
    assert_eq!(paseo_sec["badge"], "2명");
    assert!(find(&all, "m6_rt:paseo").is_some_and(|b| b["label"] == "Paseo"));

    // Card label: line 1 `addr\tjob`, clean line 2, line 3 `agent · model · 추론 raw`.
    let label_of = |tree: &Value, uri: &str| -> String {
        fn walk(n: &Value, uri: &str) -> Option<String> {
            if n["key"].as_str().is_some_and(|k| k.starts_with("m6_ag:") && k.ends_with(uri)) {
                return n["label"].as_str().map(str::to_string);
            }
            ["children"].iter().filter_map(|f| n[*f].as_array()).flatten().find_map(|c| walk(c, uri))
        }
        walk(tree, uri).unwrap_or_else(|| panic!("no card for {uri}"))
    };
    let w1 = label_of(&all, "herdr://wsl/w1");
    let l: Vec<&str> = w1.split('\n').collect();
    assert_eq!(l.len(), 3, "3-line card: {w1:?}");
    assert!(l[0].ends_with("\t워커 중급"), "job badge: {w1:?}");
    assert!(!l[1].contains("Sonnet") && !l[1].contains("워커"), "line 2 must stay clean: {w1:?}");
    assert_eq!(l[2], "Claude Code · Sonnet 5.5 · 추론 high");
    let root = label_of(&all, "herdr://t1");
    assert!(root.split('\n').next().unwrap().ends_with("\t루트"), "{root:?}");
    assert!(root.ends_with("Claude Code · Opus 5.5 · 추론 xhigh"), "{root:?}");
    let w2 = label_of(&all, "herdr://wsl/w2");
    assert!(w2.ends_with("Codex · GPT-6.2 Sol · 추론 —"), "missing effort shows 추론 —: {w2:?}");
    let p1 = label_of(&all, "paseo://wsl/p1");
    assert!(p1.ends_with("Grok · Gemini 4 Neon · 추론 high"), "effort falls back to model suffix: {p1:?}");
    let p2 = label_of(&all, "paseo://wsl/p2");
    assert!(p2.ends_with("Claude Code · — · 추론 —"), "{p2:?}");
    assert!(p2.split('\n').next().unwrap().ends_with("\t기획"), "{p2:?}");

    // Filter env=paseo: only Paseo section and cards; counts follow the filter.
    let pas = tree(json!({ "agent_env": "paseo" })).await;
    assert!(find(&pas, "envsec:paseo").is_some());
    assert!(find(&pas, "envsec:herdr").is_none(), "herdr section must vanish");
    assert_eq!(find(&pas, "m6_agenv:paseo").unwrap()["pressed"], true);
    assert!(find(&pas, "m6_agenv:all").unwrap()["pressed"].is_null());
    assert_eq!(find(&pas, "m6_agenv:all").unwrap()["badge"], "5", "chip counts stay global");
    assert_eq!(find(&pas, "m6_agf:run").unwrap()["badge"], "0", "작업 count follows env filter");
    let pas_s = pas.to_string();
    assert!(!pas_s.contains("herdr://"), "no herdr card under paseo filter");
    let her = tree(json!({ "agent_env": "herdr" })).await;
    assert_eq!(find(&her, "m6_agf:run").unwrap()["badge"], "2");
    assert!(find(&her, "envsec:paseo").is_none());

    // Collapsed section drops its children but keeps header.
    let col = tree(json!({ "envsec:herdr": false })).await;
    let sec = find(&col, "envsec:herdr").unwrap();
    assert!(!sec["open"].as_bool().unwrap_or(false));
    assert!(sec["children"].as_array().is_none_or(Vec::is_empty));
}

#[tokio::test]
async fn hub_api_mock006_v3_review_fixes_regression() {
    let tok = "mock006-fix-tok";
    let (_tmp, app) = test_app(Some(tok)).await;

    // 1. P1 #1: Agents meta.job / meta.keep & Issues tab effective role
    for body in [
        json!({
            "uri": "herdr://t101",
            "role": "root",
            "program": "grok",
            "status": "done",
            "project": "/path/to/o-mode-core",
            "meta": { "job": null }
        }),
        json!({
            "uri": "herdr://wsl/t12j",
            "parent_uri": "herdr://t101",
            "role": "worker",
            "program": "grok",
            "model": "gemini-4-neon",
            "status": "idle",
            "project": "/path/to/sample-app",
            "meta": { "job": "lead", "tabName": "#55 sample-app 총괄" }
        }),
        json!({
            "uri": "herdr://wsl/t15k",
            "parent_uri": "herdr://t101",
            "role": "worker",
            "program": "codex",
            "status": "idle",
            "project": "/path/to/o-mode-core",
            "meta": { "job": "worker-mid", "keep": true }
        }),
        json!({
            "uri": "herdr://wsl/t15g",
            "parent_uri": "herdr://t101",
            "role": "worker",
            "program": "codex",
            "status": "working",
            "project": "/path/to/o-mode-core",
            "meta": { "job": "reviewer" }
        }),
        json!({
            "uri": "herdr://wsl/t15d",
            "parent_uri": "herdr://t101",
            "role": "worker",
            "program": "claude",
            "status": "idle",
            "project": "/path/to/o-mode-core",
            "meta": { "job": "designer" }
        }),
    ] {
        let (st, _) = send_json(&app, Method::POST, "/api/v1/agents", Some(tok), Some(body)).await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let (st, iss) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({
            "id": 401,
            "title": "Review role check",
            "by": "herdr://t101",
            "todos": [{ "n": 1, "text": "Audit PR", "state": "doing", "agent": "herdr://wsl/t15g" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(iss["id"], 401);

    let (st, ag_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=agents&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ag_s = serde_json::to_string(&ag_tree["body"]).unwrap();
    assert!(
        ag_s.contains("\"key\":\"m6_ag:idle:grok:herdr://wsl/t12j\""),
        "lead with role=worker & meta.job=lead must be idle (permanent), not fin: {ag_s}"
    );
    assert!(
        !ag_s.contains("\"key\":\"m6_ag:fin:grok:herdr://wsl/t12j\""),
        "lead must never be marked fin: {ag_s}"
    );
    assert!(ag_s.contains("#55 sample-app 총괄"), "lead label should show 총괄: {ag_s}");
    assert!(
        ag_s.contains("\"key\":\"m6_ag:idle:codex:herdr://wsl/t15k\""),
        "meta.keep=true agent must be idle (permanent), not fin: {ag_s}"
    );
    assert!(
        ag_s.contains("\"key\":\"m6_ag:run:codex:herdr://wsl/t15g\"") && ag_s.contains("\\t리뷰\\n"),
        "meta.job=reviewer must render 리뷰 badge: {ag_s}"
    );
    assert!(
        ag_s.contains("\"key\":\"m6_ag:fin:claude:herdr://wsl/t15d\"") && ag_s.contains("\\t디자인\\n"),
        "idle non-permanent meta.job=designer must render 디자인 badge: {ag_s}"
    );

    let iss_state = serde_json::to_string(&json!({ "open:401": true })).unwrap();
    let (st, iss_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=issues&viewport=compact&state={}",
            urlencoding_simple(&iss_state)
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let iss_s = serde_json::to_string(&iss_tree["body"]).unwrap();
    assert!(
        iss_s.contains("wsl/t15g · 리뷰어"),
        "issues_tab agent_who_label must resolve meta.job=reviewer: {iss_s}"
    );

    // 2. P1 #2: Finalized docs lastAnswer structured reply -> clean 1-line summary (no 기타 — / header)
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/DEC-004-hub.html",
            "id": "DEC-004",
            "kind": "decision",
            "title": "단일 허브 아키텍처",
            "state": "final",
            "lastAnswer": {
                "at": "2026-12-08T01:29:49.355Z",
                "to": "herdr://t101",
                "text": "[o-mode DEC-004] 답변\nD1: 1 (로컬 단일 HTTP/JSON 허브 데몬 + 단일 소유자 SQLite WAL)\nD2: 1 (Windows 네이티브 호스트)\n추가 지시: 컨테이너 검토"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/MOCK-006-final.html",
            "id": "MOCK-006",
            "kind": "mockup",
            "title": "사이드 4탭 최종",
            "state": "final",
            "lastAnswer": {
                "at": "2026-12-08T13:54:40.144Z",
                "to": "herdr://t11t",
                "text": "[o-mode MOCK-006] 답변\nD5: 기타 — 1안 에서 관계 표시에 로고 추가"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, doc_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=docs&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let doc_s = serde_json::to_string(&doc_tree["body"]).unwrap();
    assert!(
        doc_s.contains("확정: 로컬 단일 HTTP/JSON 허브 데몬 + 단일 소유자 SQLite WAL · Windows 네이티브 호스트"),
        "DEC-004 must render clean 1-line summary: {doc_s}"
    );
    assert!(
        doc_s.contains("확정: 1안 에서 관계 표시에 로고 추가"),
        "MOCK-006 must strip 기타 — prefix: {doc_s}"
    );
    assert!(!doc_s.contains("기타 — "), "docs conclusion must not contain 기타 — : {doc_s}");
    assert!(!doc_s.contains("[o-mode DEC-004] 답변"), "docs conclusion must strip header: {doc_s}");
    assert!(!doc_s.contains("[o-mode MOCK-006] 답변"), "docs conclusion must strip header: {doc_s}");

    // 3. P2 #5: Empty qown does not advance tab, close textarea, or mark part answered
    let (st, q_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "멀티파트 빈 입력 테스트",
            "from": "herdr://wsl/t15g",
            "parts": [
                { "id": "D1", "text": "첫 번째", "opts": ["안 1", "안 2"], "rec": 1 },
                { "id": "D2", "text": "두 번째", "opts": ["안 A", "안 B"], "rec": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_res["id"].as_i64().unwrap();

    let bad_q_state = serde_json::to_string(&json!({
        format!("qpick:{qid}:D1"): "own",
        format!("qown:{qid}:D1"): "   ",
        format!("qown_open:{qid}:D1"): false,
        format!("qtab:{qid}"): "D2"
    }))
    .unwrap();
    let (st, q_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=questions&viewport=compact&state={}",
            urlencoding_simple(&bad_q_state)
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let q_s = serde_json::to_string(&q_tree["body"]).unwrap();
    assert!(
        q_s.contains(&format!("\"key\":\"m6_qtab:{qid}:D1:todo\"")),
        "empty qown must keep D1 as todo: {q_s}"
    );
    assert!(
        !q_s.contains(&format!("\"key\":\"m6_qtab:{qid}:D1:done\"")),
        "empty qown must NOT mark D1 as done: {q_s}"
    );
    assert!(
        q_s.contains(&format!("\"key\":\"q_ptxt_{qid}_D1\"")),
        "empty qown must keep custom textarea open on D1 (not jump to D2): {q_s}"
    );

    // 4. P2 #7: Docs filter 0 results still renders m6_empty even when review_docs is non-empty
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": "/path/to/MOCK-009-review.html",
            "id": "MOCK-009",
            "kind": "mockup",
            "title": "검토 대기 목업",
            "state": "review",
            "open": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let rpt_filter_state = serde_json::to_string(&json!({ "doc_filter": "rpt" })).unwrap();
    let (st, doc_rpt_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=docs&viewport=compact&state={}",
            urlencoding_simple(&rpt_filter_state)
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let doc_rpt_s = serde_json::to_string(&doc_rpt_tree["body"]).unwrap();
    assert!(!doc_rpt_s.contains("\"key\":\"m6_doc_review\""), "docs tab must not render review queue: {doc_rpt_s}");
    assert!(
        doc_rpt_s.contains("\"key\":\"m6_empty\"") && doc_rpt_s.contains("조건에 맞는 문서가 없습니다."),
        "0 filtered docs must render empty state when open mockup doc is filtered out by rpt: {doc_rpt_s}"
    );
}

#[tokio::test]
async fn hub_api_mock006_v3_array_answer_parts_questions_log_and_docs_conclusion() {
    let tok = "mock006-arr-parts-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    let doc_path = "/path/to/MOCK-005-omode-issues-ux.html";

    // 1. Seed MOCK-005 doc + 2-part (D1, D2) open question linked to MOCK-005
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": doc_path,
            "id": "MOCK-005",
            "kind": "mockup",
            "title": "이슈 탭 UX 개선",
            "state": "review",
            "open": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, q_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "[MOCK-005] D1/D2 결정 요청",
            "from": "herdr://wsl/t15k",
            "doc": doc_path,
            "issue": 135,
            "parts": [
                { "id": "D1", "text": "기본 카드 밀도", "opts": ["1안 — 간략 기본", "2안 — 자세히 기본"], "rec": 1 },
                { "id": "D2", "text": "묶기 기준", "opts": ["1안 — 상태별", "2안 — 프로젝트별"], "rec": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_res["id"].as_i64().unwrap();

    // 2. Submit via POST /api/v1/docs/answer with D1 numbered choice + D2 custom text
    let (st, ans_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/answer",
        Some(tok),
        Some(json!({
            "path": doc_path,
            "doc_id": "MOCK-005",
            "text": "[o-mode MOCK-005] 답변\nD1: 1 (1안 — 간략 기본)\nD2: 기타 — 프로젝트별 정렬 + 접기\n추가 지시: 모바일 여백 축소",
            "by": "doc-viewer"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let resolved = ans_res["resolved_questions"].as_array().unwrap();
    assert_eq!(resolved.len(), 1, "expected 1 linked question auto-resolved: {ans_res}");

    // Confirm stored answer.parts is a JSON Array (production shape from POST /api/v1/docs/answer)
    let (st, qs_list) = send_json(&app, Method::GET, "/api/v1/questions", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let q_item = qs_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["id"].as_i64() == Some(qid))
        .expect("question present");
    assert!(
        q_item["answer"]["parts"].is_array(),
        "POST /api/v1/docs/answer must store answer.parts as JSON Array: {q_item}"
    );
    assert_eq!(q_item["answer"]["parts"].as_array().unwrap().len(), 2);

    // 3. Questions tab decision log (q_filter=log) must emit 2 separate per-part rows (D1 & D2)
    let log_state = serde_json::to_string(&json!({ "q_filter": "log" })).unwrap();
    let (st, q_log_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=questions&viewport=compact&state={}",
            urlencoding_simple(&log_state)
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let q_log_s = serde_json::to_string(&q_log_tree["body"]).unwrap();
    assert!(
        q_log_s.contains("결정 기록 2"),
        "decision log badge must count 2 array parts: {q_log_s}"
    );
    assert!(
        q_log_s.contains(&format!("\"key\":\"m6_lr:{qid}:0\"")),
        "decision log must emit first per-part row: {q_log_s}"
    );
    assert!(
        q_log_s.contains(&format!("\"key\":\"m6_lr:{qid}:1\"")),
        "decision log must emit second per-part row: {q_log_s}"
    );
    assert!(
        q_log_s.contains("MOCK-005 D1 · #135") && q_log_s.contains("1안 — 간략 기본"),
        "D1 row must show unwrapped choice & part id: {q_log_s}"
    );
    assert!(
        q_log_s.contains("MOCK-005 D2 · #135") && q_log_s.contains("프로젝트별 정렬 + 접기"),
        "D2 row must show custom answer & part id: {q_log_s}"
    );

    // 4. Finalize doc (open: 0, state: final) and verify Docs tab conclusion row derives from Array answer.parts
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "path": doc_path,
            "id": "MOCK-005",
            "kind": "mockup",
            "title": "이슈 탭 UX 개선",
            "state": "final",
            "open": 0
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Docs tab conclusion row must emit a single-line summary containing BOTH D1 & D2 with no \n and no '기타 — '
    let (st, docs_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=docs&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    fn find_node_by_key<'a>(node: &'a Value, target: &str) -> Option<&'a Value> {
        if node.get("key").and_then(Value::as_str) == Some(target) {
            return Some(node);
        }
        for field in ["children", "header_extra", "summary"] {
            if let Some(arr) = node.get(field).and_then(Value::as_array) {
                for ch in arr {
                    if let Some(found) = find_node_by_key(ch, target) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    let doc_key = format!("m6_dr:conc:{doc_path}");
    let doc_row = find_node_by_key(&docs_tree["body"], &doc_key)
        .unwrap_or_else(|| panic!("missing conclusion doc row `{doc_key}` in {}", docs_tree["body"]));
    let label = doc_row["label"].as_str().unwrap();
    let lines: Vec<&str> = label.split('\n').collect();
    assert_eq!(
        lines.len(),
        2,
        "m6_dr label must have exactly 1 header line + 1 single-line conclusion (no extra \\n): {label:?}"
    );
    let conc = lines[1];
    assert!(
        conc.starts_with("확정: "),
        "conclusion must start with 확정: prefix: {conc:?}"
    );
    assert!(
        conc.contains("1안 — 간략 기본"),
        "conclusion must include D1 choice: {conc:?}"
    );
    assert!(
        conc.contains("프로젝트별 정렬 + 접기"),
        "conclusion must include D2 custom choice: {conc:?}"
    );
    assert!(
        !conc.contains("기타 — "),
        "conclusion must strip 기타 — prefix: {conc:?}"
    );
    assert!(
        !conc.contains("D1: 1 ("),
        "conclusion must strip raw D1: 1 (...) prefix: {conc:?}"
    );
    assert!(
        !conc.contains("[o-mode "),
        "conclusion must strip [o-mode ...] header: {conc:?}"
    );
}

#[tokio::test]
async fn hub_api_mock006_v3_unnamed_question_parts_pick_submit_and_cleanup() {
    let tok = "mock006-unnamed-parts-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    fn find_node_by_key<'a>(node: &'a Value, target: &str) -> Option<&'a Value> {
        if node.get("key").and_then(Value::as_str) == Some(target) {
            return Some(node);
        }
        for field in ["children", "header_extra", "summary"] {
            if let Some(arr) = node.get(field).and_then(Value::as_array) {
                for ch in arr {
                    if let Some(found) = find_node_by_key(ch, target) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    // 1. Register a 2-part question whose parts omit both `id` and `key`
    let (st, q_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "무기명 파트 질문 테스트",
            "from": "herdr://wsl/t15n",
            "issue": 136,
            "parts": [
                { "text": "색상 테마", "opts": ["라이트", "다크"], "rec": 1 },
                { "text": "강조 색", "opts": ["파랑", "초록"], "rec": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q_res["id"].as_i64().unwrap();

    // 2. Initial questions tree must use unified p1/p2 fallback keys (not D1/D2)
    let (st, init_tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=questions&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        find_node_by_key(&init_tree["body"], &format!("m6_qtab:{qid}:p1:todo")).is_some(),
        "unnamed part 1 must use p1 tab key: {}",
        init_tree["body"]
    );
    assert!(
        find_node_by_key(&init_tree["body"], &format!("m6_qtab:{qid}:p2:todo")).is_some(),
        "unnamed part 2 must use p2 tab key: {}",
        init_tree["body"]
    );
    let opt2 = find_node_by_key(&init_tree["body"], "m6_opt:2")
        .expect("option 2 button present on p1");
    assert_eq!(opt2["action"]["set"][format!("qpick:{qid}:p1")], json!(2));
    assert_eq!(opt2["action"]["set"][format!("qtab:{qid}")], json!("p2"));

    // 3. Review tab (__submit) with user picking option 2 on p1 and custom text on p2
    let review_state = json!({
        format!("qpick:{qid}:p1"): 2,
        format!("qpick:{qid}:p2"): "own",
        format!("qown:{qid}:p2"): "커스텀 시안",
        format!("qown_open:{qid}:p2"): false,
        format!("qtab:{qid}"): "__submit"
    });
    let (st, rev_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=questions&viewport=compact&state={}",
            urlencoding_simple(&serde_json::to_string(&review_state).unwrap())
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let send_btn = find_node_by_key(&rev_tree["body"], &format!("m6_qsend:{qid}"))
        .expect("submit button present on review tab");
    assert!(
        !send_btn["disabled"].as_bool().unwrap_or(false),
        "submit button must be enabled once all unnamed parts are picked: {send_btn}"
    );
    let submit_payload = send_btn["action"]["payload"].clone();
    assert_eq!(submit_payload["parts"]["p1"], json!(2));
    assert_eq!(submit_payload["part_texts"]["p2"], json!("커스텀 시안"));

    // 4. Execute answer_question using the exact submit payload emitted by the UI tree
    let (st, act_res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "answer_question",
            "payload": submit_payload,
            "fields": {},
            "tab": "questions",
            "viewport": "compact",
            "state": review_state
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(act_res["ok"], json!(true));
    let clear_keys: Vec<&str> = act_res["clear_keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in [
        format!("qpick:{qid}:p1"),
        format!("qown:{qid}:p1"),
        format!("qown_open:{qid}:p1"),
        format!("q_ptxt_{qid}_p1"),
        format!("qpick:{qid}:p2"),
        format!("qown:{qid}:p2"),
        format!("qown_open:{qid}:p2"),
        format!("q_ptxt_{qid}_p2"),
        format!("qtab:{qid}"),
    ] {
        assert!(
            clear_keys.contains(&expected.as_str()),
            "missing `{expected}` in clear_keys: {clear_keys:?}"
        );
    }

    // 5. Stored question answer must preserve user pick (choice 2 = 다크, NOT rec 1 = 라이트)
    let (st, q_saved) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/questions/{qid}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q_saved["status"], "answered");
    assert_eq!(q_saved["answer"]["parts"]["p1"]["choice"], json!(2));
    assert_eq!(q_saved["answer"]["parts"]["p1"]["label"], json!("다크"));
    assert!(q_saved["answer"]["parts"]["p2"]["choice"].is_null());
    assert_eq!(q_saved["answer"]["parts"]["p2"]["text"], json!("커스텀 시안"));
    assert_eq!(
        q_saved["answer"]["parts"]["p2"]["label"],
        json!("기타 — 커스텀 시안")
    );

    // 6. Decision log renders both unnamed parts cleanly
    let log_state = serde_json::to_string(&json!({ "q_filter": "log" })).unwrap();
    let (st, log_tree) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/ui/tree?tab=questions&viewport=compact&state={}",
            urlencoding_simple(&log_state)
        ),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let log_s = serde_json::to_string(&log_tree["body"]).unwrap();
    assert!(log_s.contains(&format!("\"key\":\"m6_lr:{qid}:0\"")), "missing p1 log row: {log_s}");
    assert!(log_s.contains(&format!("\"key\":\"m6_lr:{qid}:1\"")), "missing p2 log row: {log_s}");
    assert!(log_s.contains("다크") && log_s.contains("커스텀 시안"), "log labels missing: {log_s}");
}

/// Seed one issue #401 with one active TODO on agent t401 (status `blocked` or `working`).
/// With `question` the TODO is `ask` and an open question exists. Return the Issues-tab
/// JSON (wide, then compact list) and the Relations-tab JSON, plus the question id.
async fn issue150_trees(question: bool) -> (String, String, String, i64) {
    let tok = "issue150-token";
    let (_tmp, app) = test_app(Some(tok)).await;
    let status = if question { "working" } else { "blocked" };
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(tok),
        Some(json!({ "uri": "herdr://wsl/t401", "role": "worker-mid", "program": "claude", "status": status, "project": "/path/to/o-mode-core" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 401, "title": "issue 150 case", "by": "herdr://wsl/t401" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let todo_state = if question { "ask" } else { "doing" };
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/401/todos",
        Some(tok),
        Some(json!({ "text": "Case todo", "state": todo_state, "agent": "herdr://wsl/t401" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mut qid = 0;
    if question {
        let (st, q) = send_json(
            &app,
            Method::POST,
            "/api/v1/questions",
            Some(tok),
            Some(json!({ "text": "범위 확인", "from": "herdr://wsl/t401", "issue": 401, "todo": 1, "opts": ["예", "아니오"], "rec": 0 })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        qid = q["id"].as_i64().unwrap();
    }
    let list = "%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22full%22%7D";
    let mut out = Vec::new();
    for uri in [
        "/api/v1/ui/tree?tab=issues&viewport=wide".to_string(),
        format!("/api/v1/ui/tree?tab=issues&viewport=compact&state={list}"),
        "/api/v1/ui/tree?tab=agents&viewport=compact".to_string(),
    ] {
        let (st, tree) = send_json(&app, Method::GET, &uri, Some(tok), None).await;
        assert_eq!(st, StatusCode::OK);
        out.push(serde_json::to_string(&tree["body"]).unwrap());
    }
    let rel = out.pop().unwrap();
    let list_s = out.pop().unwrap();
    let wide = out.pop().unwrap();
    (wide, list_s, rel, qid)
}

#[tokio::test]
async fn hub_api_terminal_block_without_question_shows_terminal_cta_not_question() {
    let (wide, list, rel, _) = issue150_trees(false).await;
    // Expanded card: badge, pill, and terminal button. No question copy or question button.
    assert!(wide.contains("⚠ 터미널 확인"), "expanded card badge");
    assert!(wide.contains("터미널 확인 대기"), "expanded card pill");
    assert!(wide.contains("터미널 열기"), "expanded card terminal button");
    // Collapsed attention row.
    assert!(list.contains("터미널 확인 필요"), "collapsed row text");
    assert!(list.contains("터미널 열기"), "collapsed row terminal button");
    for (name, s) in [("wide", &wide), ("list", &list), ("relations", &rel)] {
        assert!(!s.contains("질문 열기"), "{name}: no 질문 열기 without an open question");
        assert!(!s.contains("답 필요"), "{name}: no 답 필요 without an open question");
        assert!(!s.contains("답 기다림"), "{name}: no 답 기다림 without an open question");
    }
    assert!(rel.contains("터미널 확인"), "relations tab shows 터미널 확인");
}

#[tokio::test]
async fn hub_api_open_question_keeps_answer_copy_and_question_cta() {
    let (wide, list, rel, qid) = issue150_trees(true).await;
    assert!(wide.contains("? 답 필요"), "expanded card badge");
    assert!(wide.contains("? 답 기다림"), "expanded card pill");
    assert!(wide.contains(&format!("질문 열기 · Q{qid}")), "expanded card question button");
    assert!(list.contains("답 기다림 · "), "collapsed row text");
    assert!(list.contains(&format!("질문 열기 · Q{qid}")), "collapsed row question button");
    assert!(rel.contains("답 기다림"), "relations tab keeps 답 기다림");
    for (name, s) in [("wide", &wide), ("list", &list), ("relations", &rel)] {
        assert!(!s.contains("터미널 확인"), "{name}: no terminal-check copy when a question is open");
    }
}

/// Collect every `button` node (label, action) in a UI tree JSON value.
fn issue150_buttons(v: &Value, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Object(m) => {
            if m.get("type").and_then(Value::as_str) == Some("button")
                && let Some(l) = m.get("label").and_then(Value::as_str)
            {
                out.push((
                    l.to_string(),
                    m.get("action").cloned().unwrap_or(Value::Null),
                ));
            }
            m.values().for_each(|c| issue150_buttons(c, out));
        }
        Value::Array(a) => a.iter().for_each(|c| issue150_buttons(c, out)),
        _ => {}
    }
}

/// Seed #402 with the given TODO payloads, then return the issues-tab tree body for `query`.
async fn issue150_issue_tree(status: &str, todos: Vec<Value>, query: &str) -> Value {
    let tok = "issue150-token";
    let (_tmp, app) = test_app(Some(tok)).await;
    for uri in ["herdr://wsl/t402", "herdr://wsl/t403"] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/agents",
            Some(tok),
            Some(json!({ "uri": uri, "role": "worker-mid", "program": "claude", "status": status, "project": "/path/to/o-mode-core" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 402, "title": "issue 150 extra", "by": "herdr://wsl/t402" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    for t in todos {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/402/todos",
            Some(tok),
            Some(t),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }
    let (st, tree) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/ui/tree?tab=issues&{query}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tree["body"].clone()
}

#[tokio::test]
async fn hub_api_terminal_cta_focuses_agent_and_falls_back_when_agent_absent() {
    // Focus action carries the agent URI.
    let body = issue150_issue_tree(
        "blocked",
        vec![json!({ "text": "Case todo", "state": "doing", "agent": "herdr://wsl/t402" })],
        "viewport=wide",
    )
    .await;
    let mut btns = Vec::new();
    issue150_buttons(&body, &mut btns);
    let (_, act) = btns
        .iter()
        .find(|(l, _)| l == "터미널 열기")
        .expect("terminal button");
    let act_s = act.to_string();
    assert!(act_s.contains("focus_agent"), "focus_agent action: {act_s}");
    assert!(
        act_s.contains("herdr://wsl/t402"),
        "agent uri in action: {act_s}"
    );

    // Compact collapsed list row, TODO has no agent: expand button, no question button.
    let compact = "viewport=compact&state=%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22compact%22%7D";
    let body = issue150_issue_tree(
        "working",
        vec![json!({ "text": "Case todo", "state": "ask" })],
        compact,
    )
    .await;
    let mut btns = Vec::new();
    issue150_buttons(&body, &mut btns);
    let s = body.to_string();
    assert!(s.contains("터미널 확인 필요"), "collapsed row text: {s}");
    assert!(
        btns.iter().any(|(l, _)| l == "펼쳐서 확인"),
        "fold_check_btn: {btns:?}"
    );
    assert!(
        btns.iter().all(|(l, _)| !l.starts_with("질문 열기")),
        "no question button"
    );
    assert!(
        !s.contains("터미널 열기"),
        "no terminal button without agent"
    );
}

#[tokio::test]
async fn hub_api_parallel_header_splits_answer_terminal_and_working() {
    // One free doing TODO, one ask TODO with no open question: 1 작업 중 + 1 터미널 확인.
    let body = issue150_issue_tree(
        "working",
        vec![
            json!({ "text": "Work todo", "state": "doing", "agent": "herdr://wsl/t402" }),
            json!({ "text": "Ask todo", "state": "ask", "agent": "herdr://wsl/t403" }),
        ],
        "viewport=wide",
    )
    .await;
    let s = body.to_string();
    assert!(
        s.contains("병렬 실행 · 1 작업 중 · 1 터미널 확인"),
        "parallel title: {s}"
    );
    assert!(
        !s.contains("답 필요 ·") && !s.contains(" 답 필요\""),
        "no answer count: {s}"
    );
    assert!(
        !s.contains("\"? "),
        "stage glyph/badge `?` needs an open question"
    );

    // Blocked agent: its doing TODOs are not counted as 작업 중.
    let body = issue150_issue_tree(
        "blocked",
        vec![
            json!({ "text": "One", "state": "doing", "agent": "herdr://wsl/t402" }),
            json!({ "text": "Two", "state": "doing", "agent": "herdr://wsl/t403" }),
        ],
        "viewport=wide",
    )
    .await;
    let s = body.to_string();
    assert!(
        s.contains("병렬 실행 · 0 작업 중 · 2 터미널 확인"),
        "blocked title: {s}"
    );
}

#[tokio::test]
async fn hub_api_same_agent_multiple_doing_todos_not_parallel() {
    let compact = "viewport=compact&state=%7B%22issue_layout%22%3A%22list%22%2C%22issue_density%22%3A%22compact%22%7D";
    let not_parallel = |s: &str| {
        for bad in ["병렬 실행", "병렬 2", "tl_pb:", "ix_par"] {
            assert!(!s.contains(bad), "unexpected {bad}: {s}");
        }
    };

    // One agent, two spellings (prefix + case): starting the 2nd doing TODO demotes the 1st
    // to queued (`todo`), so only 1 active card renders under `tl_act_one:` and the 1st stays
    // visible under `아직 안 한 일`.
    let todos = || {
        vec![
            json!({ "text": "Umbrella todo", "state": "doing", "agent": "herdr://wsl/t402" }),
            json!({ "text": "Step todo", "state": "doing", "agent": "WSL/T402" }),
        ]
    };
    let open = "viewport=wide&state=%7B%22open%3A402%22%3Atrue%7D";
    let s = issue150_issue_tree("working", todos(), open)
        .await
        .to_string();
    not_parallel(&s);
    assert!(s.contains("tl_act_one:"), "single-agent block: {s}");
    assert!(s.contains("Umbrella todo") && s.contains("Step todo"), "{s}");
    assert!(
        s.contains("\"key\":\"todo:402:2:doing\"") && !s.contains("\"key\":\"todo:402:1:doing\""),
        "only one active card for same agent: {s}"
    );
    assert!(s.contains("아직 안 한 일 1"), "demoted todo visible in remaining: {s}");
    let s = issue150_issue_tree("working", todos(), compact)
        .await
        .to_string();
    not_parallel(&s);
    assert!(s.contains("m6_ic_run"), "compact run card: {s}");

    // Two unassigned doing TODOs: not parallel.
    let s = issue150_issue_tree(
        "working",
        vec![
            json!({ "text": "Free one", "state": "doing" }),
            json!({ "text": "Free two", "state": "doing" }),
        ],
        "viewport=wide",
    )
    .await
    .to_string();
    assert!(!s.contains("병렬"), "unassigned: {s}");

    // Two agents, three doing TODOs: same-agent 1st TODO demotes to remaining; parallel shows 2.
    let three = || {
        vec![
            json!({ "text": "A one", "state": "doing", "agent": "herdr://wsl/t402" }),
            json!({ "text": "A two", "state": "doing", "agent": "herdr://wsl/t402" }),
            json!({ "text": "B one", "state": "doing", "agent": "herdr://wsl/t403" }),
        ]
    };
    for q in [open, compact] {
        let s = issue150_issue_tree("working", three(), q).await.to_string();
        assert!(s.contains("병렬 2"), "{q}: {s}");
        assert!(!s.contains("병렬 3"), "{q}: {s}");
    }
    let s = issue150_issue_tree("working", three(), open)
        .await
        .to_string();
    assert!(s.contains("병렬 실행 · 2 작업 중"), "counts 2 active cards: {s}");
    assert!(s.contains("아직 안 한 일 1"), "A one visible in remaining: {s}");
}

#[tokio::test]
async fn hub_api_update_todo_demotes_same_agent_other_doing_todos() {
    let tok = "issue165-token";
    let (_tmp, app) = test_app(Some(tok)).await;
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 501, "title": "single agent patch", "by": "herdr://wsl/t501" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    for (text, state, agent) in [
        ("First", "doing", "herdr://wsl/t501"),
        ("Second", "todo", "wsl/t501"),
        ("Other agent", "doing", "herdr://wsl/t502"),
        ("Asking", "ask", "herdr://wsl/t501"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues/501/todos",
            Some(tok),
            Some(json!({ "text": text, "state": state, "agent": agent })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // PATCH todo #2 to doing -> demotes #1 (same agent doing), preserves #3 (other agent) and #4 (ask).
    let (st, _) = send_json(
        &app,
        Method::PATCH,
        "/api/v1/issues/501/todos/2",
        Some(tok),
        Some(json!({ "state": "doing" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, iss) = send_json(&app, Method::GET, "/api/v1/issues/501", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let todos = iss["todos"].as_array().expect("todos");
    let state_of = |n: i64| {
        todos
            .iter()
            .find(|t| t["n"].as_i64() == Some(n))
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(state_of(1), "todo");
    assert_eq!(state_of(2), "doing");
    assert_eq!(state_of(3), "doing");
    assert_eq!(state_of(4), "ask");

    // Cross-runtime collision check: paseo://wsl/t501 must NOT collide with herdr://wsl/t501.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/501/todos",
        Some(tok),
        Some(json!({ "text": "Paseo same id", "state": "doing", "agent": "paseo://wsl/t501" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, iss) = send_json(&app, Method::GET, "/api/v1/issues/501", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let todos = iss["todos"].as_array().expect("todos");
    let st_after = |n: i64| {
        todos
            .iter()
            .find(|t| t["n"].as_i64() == Some(n))
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(st_after(2), "doing", "herdr://wsl/t501 must not be demoted by paseo://wsl/t501");
    assert_eq!(st_after(5), "doing", "paseo://wsl/t501 stays doing");

    // doc_answer resuming todo #4 (ask -> doing) on herdr://wsl/t501 must demote #2 (doing -> todo).
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs",
        Some(tok),
        Some(json!({
            "id": "DEC-501",
            "path": "/tmp/DEC-501.html",
            "kind": "decision",
            "title": "Cross-check doc"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({
            "text": "Approve DEC-501?",
            "from": "herdr://wsl/t501",
            "issue": 501,
            "todo": 4,
            "doc": "/tmp/DEC-501.html",
            "opts": ["Approve", "Reject"],
            "rec": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/docs/DEC-501/answers",
        Some(tok),
        Some(json!({ "text": "1", "by": "user" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, iss) = send_json(&app, Method::GET, "/api/v1/issues/501", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let todos = iss["todos"].as_array().expect("todos");
    let st_doc = |n: i64| {
        todos
            .iter()
            .find(|t| t["n"].as_i64() == Some(n))
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(st_doc(4), "doing", "doc_answer resumes #4 to doing");
    assert_eq!(st_doc(2), "todo", "doc_answer demotes same-agent #2 to todo");
    assert_eq!(st_doc(5), "doing", "paseo://wsl/t501 stays untouched");
}

#[tokio::test]
async fn hub_api_agents_tab_links_root_raised_question_through_todo() {
    let tok = "issue150-token";
    let (_tmp, app) = test_app(Some(tok)).await;
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/agents",
        Some(tok),
        Some(json!({ "uri": "herdr://wsl/t403", "role": "worker-mid", "program": "claude", "status": "working", "project": "/path/to/o-mode-core" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 403, "title": "root raised", "by": "herdr://wsl/t403" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/403/todos",
        Some(tok),
        Some(json!({ "text": "Case todo", "state": "ask", "agent": "herdr://wsl/t403" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    // Question raised by root: `from` is not the todo agent.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/questions",
        Some(tok),
        Some(json!({ "text": "범위 확인", "from": "herdr://wsl/root", "issue": 403, "todo": 1, "opts": ["예", "아니오"], "rec": 0 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, tree) = send_json(
        &app,
        Method::GET,
        "/api/v1/ui/tree?tab=agents&viewport=compact",
        Some(tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let s = tree["body"].to_string();
    assert!(s.contains("답 기다림"), "agents tab shows 답 기다림: {s}");
    assert!(
        !s.contains("터미널 확인"),
        "agents tab has no terminal-check copy: {s}"
    );
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}



/// Copy policy/ and roles/ into a temp repo. With `readonly`, lock both dirs
/// like the Docker image mounts, so writes must go to the data overlay.
async fn roles_app(token: &str, readonly: bool) -> (TempDir, PathBuf, PathBuf, axum::Router) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let repo_root = tmp.path().join("repo");
    let policy_dir = repo_root.join("policy");
    let roles_dir = repo_root.join("roles");
    let real_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    copy_dir_files(&real_root.join("policy"), &policy_dir);
    copy_dir_files(&real_root.join("roles"), &roles_dir);
    if readonly {
        for dir in [&policy_dir, &roles_dir] {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
            }
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    }
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = HubDb::connect(data_dir.join("hub.db").to_str().unwrap()).await.unwrap();
    let app = build_router(AppState::new(
        db,
        data_dir.display().to_string(),
        Some(token.to_string()),
        policy_dir.clone(),
    ));
    (tmp, data_dir, roles_dir, app)
}

fn unlock_dirs(dirs: &[&std::path::Path]) {
    use std::os::unix::fs::PermissionsExt;
    for d in dirs {
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755));
    }
}

#[tokio::test]
async fn hub_api_roles_concurrent_creates_lose_nothing() {
    let tok = "roles-secret";
    let (tmp, _data, _roles_dir, app) = roles_app(tok, false).await;
    let mk = |k: &'static str| {
        let app = app.clone();
        tokio::spawn(async move {
            send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(json!({ "key": k, "name": k, "program": "claude" }))).await
        })
    };
    let (a, b) = (mk("role-a"), mk("role-b"));
    let ((sa, ra), (sb, rb)) = (a.await.unwrap(), b.await.unwrap());
    assert_eq!(sa, StatusCode::CREATED, "{ra}");
    assert_eq!(sb, StatusCode::CREATED, "{rb}");
    let (_, list) = send_json(&app, Method::GET, "/api/v1/roles", None, None).await;
    let keys: Vec<&str> = list["roles"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert!(keys.contains(&"role-a") && keys.contains(&"role-b"), "lost update: {keys:?}");
    drop(tmp);
}

#[tokio::test]
async fn hub_api_roles_rest_crud_lifecycle() {
    let tok = "roles-secret";
    let (tmp, _data, roles_dir, app) = roles_app(tok, false).await;

    // Writes need the bearer token.
    let (st, _) = send_json(&app, Method::POST, "/api/v1/roles", None, Some(json!({"key":"x","name":"x","program":"claude"}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, list) = send_json(&app, Method::GET, "/api/v1/roles", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["count"], 8);
    assert!(list["roles"][0]["prompt"].is_string());

    // Create (CLI shape: prompt sent as "text").
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/roles",
        Some(tok),
        Some(json!({ "key": "data-analyst", "name": "데이터 분석가", "program": "codex", "model": "free-model-1", "effort": "xhigh", "text": "# Analyst\n" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["storage"], "policy-dir");
    assert_eq!(created["role"]["prompt"], "# Analyst\n");
    assert_eq!(std::fs::read_to_string(roles_dir.join("data-analyst.md")).unwrap(), "# Analyst\n");

    // 409 duplicate, 400 bad key / blank name / blank program.
    let dup = json!({ "key": "data-analyst", "name": "a", "program": "claude" });
    let (st, _) = send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(dup)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    for bad in [
        json!({ "key": "Bad_Key", "name": "a", "program": "claude" }),
        json!({ "key": "ok-key", "name": " ", "program": "claude" }),
        json!({ "key": "ok-key", "name": "a", "program": "" }),
    ] {
        let (st, e) = send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    }
    // cursor is normalized to grok on write.
    let (st, cur) = send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(json!({ "key": "c-role", "name": "c", "program": "cursor" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(cur["role"]["program"], "grok");

    // Read one.
    let (st, one) = send_json(&app, Method::GET, "/api/v1/roles/data-analyst", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["model"], "free-model-1");

    // PATCH partial: blank program keeps current; name changes; prompt via "prompt".
    let (st, upd) = send_json(
        &app,
        Method::PATCH,
        "/api/v1/roles/data-analyst",
        Some(tok),
        Some(json!({ "name": "분석가", "program": "", "model": "", "prompt": "# New\n" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{upd}");
    assert_eq!(upd["role"]["name"], "분석가");
    assert_eq!(upd["role"]["program"], "codex");
    assert_eq!(upd["role"]["model"], "");
    assert_eq!(upd["role"]["prompt"], "# New\n");
    // Explicit blank name is rejected, not silently ignored.
    let (st, e) = send_json(&app, Method::PATCH, "/api/v1/roles/data-analyst", Some(tok), Some(json!({ "name": "  " }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    // Padded "cursor" cannot bypass the ban through the bulk policy endpoint.
    let (_, mut pol) = send_json(&app, Method::GET, "/api/v1/policy/roles", None, None).await;
    pol["roles"][0]["program"] = json!(" cursor ");
    let (st, e) = send_json(&app, Method::PUT, "/api/v1/policy/roles", Some(tok), Some(pol)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    // PUT behaves the same; unknown key -> 404 (CLI then falls back to POST).
    let (st, _) = send_json(&app, Method::PUT, "/api/v1/roles/data-analyst", Some(tok), Some(json!({ "effort": "low" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(&app, Method::PUT, "/api/v1/roles/nope", Some(tok), Some(json!({ "name": "n" }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Legacy policy endpoint still sees the new role.
    let (_, pol) = send_json(&app, Method::GET, "/api/v1/policy/roles", None, None).await;
    assert!(pol["roles"].as_array().unwrap().iter().any(|r| r["key"] == "data-analyst"));

    // Delete removes role and prompt file; then 404.
    let (st, del) = send_json(&app, Method::DELETE, "/api/v1/roles/data-analyst", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK, "{del}");
    assert_eq!(del["deleted"], "data-analyst");
    assert!(!roles_dir.join("data-analyst.md").exists());
    let (st, _) = send_json(&app, Method::GET, "/api/v1/roles/data-analyst", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = send_json(&app, Method::DELETE, "/api/v1/roles/data-analyst", Some(tok), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Events: policy.update emitted for writes.
    let (_, ev) = send_json(&app, Method::GET, "/api/v1/events?limit=50&kind=policy.update", Some(tok), None).await;
    let n = ev["items"].as_array().unwrap().len();
    assert!(n >= 4, "expected policy.update events, got {ev}");

    // Last role cannot be deleted.
    let (_, list) = send_json(&app, Method::GET, "/api/v1/roles", None, None).await;
    let keys: Vec<String> = list["roles"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap().to_string()).collect();
    for k in &keys[..keys.len() - 1] {
        let (st, _) = send_json(&app, Method::DELETE, &format!("/api/v1/roles/{k}"), Some(tok), None).await;
        assert_eq!(st, StatusCode::OK);
    }
    let last = keys.last().unwrap();
    let (st, e) = send_json(&app, Method::DELETE, &format!("/api/v1/roles/{last}"), Some(tok), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(e["error"], "last_role");
    drop(tmp);
}

#[tokio::test]
async fn hub_api_roles_readonly_overlay_crud_no_ghost() {
    let tok = "roles-secret";
    let (tmp, data_dir, roles_dir, app) = roles_app(tok, true).await;
    let policy_dir = tmp.path().join("repo").join("policy");

    // Update a base role prompt -> overlay.
    let (st, upd) = send_json(&app, Method::PATCH, "/api/v1/roles/reviewer", Some(tok), Some(json!({ "prompt": "# Overlay reviewer\n" }))).await;
    assert_eq!(st, StatusCode::OK, "{upd}");
    assert_eq!(upd["storage"], "data-overlay");
    assert_eq!(std::fs::read_to_string(data_dir.join("roles").join("reviewer.md")).unwrap(), "# Overlay reviewer\n");

    // Create a custom role -> overlay JSON + overlay prompt.
    let (st, c) = send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(json!({ "key": "custom", "name": "커스텀", "program": "claude", "prompt": "# C\n" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{c}");
    assert_eq!(c["storage"], "data-overlay");
    assert!(data_dir.join("policy").join("roles.json").exists());
    assert!(data_dir.join("roles").join("custom.md").exists());

    // Delete base role "reviewer": base file stays (read-only) but must not reappear.
    let (st, d) = send_json(&app, Method::DELETE, "/api/v1/roles/reviewer", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    assert!(roles_dir.join("reviewer.md").exists());
    assert!(!data_dir.join("roles").join("reviewer.md").exists());
    let (_, list) = send_json(&app, Method::GET, "/api/v1/roles", None, None).await;
    assert!(!list["roles"].as_array().unwrap().iter().any(|r| r["key"] == "reviewer"));
    let (_, prompts) = send_json(&app, Method::GET, "/api/v1/policy/prompts", None, None).await;
    assert!(prompts["items"].get("reviewer").is_none());

    // Re-create "reviewer" without prompt: the stale base prompt must not ghost back.
    let (st, rc) = send_json(&app, Method::POST, "/api/v1/roles", Some(tok), Some(json!({ "key": "reviewer", "name": "새 리뷰어", "program": "claude" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{rc}");
    assert_eq!(rc["role"]["prompt"].as_str().unwrap().trim(), "");

    // Delete custom role: overlay prompt removed.
    let (st, _) = send_json(&app, Method::DELETE, "/api/v1/roles/custom", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!data_dir.join("roles").join("custom.md").exists());
    let (st, _) = send_json(&app, Method::GET, "/api/v1/roles/custom", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    unlock_dirs(&[&policy_dir, &roles_dir]);
    drop(tmp);
}

#[tokio::test]
async fn hub_api_roles_sdui_create_save_delete() {
    let tok = "roles-secret";
    let (tmp, _data, roles_dir, app) = roles_app(tok, false).await;
    let action = |body: Value| send_json(&app, Method::POST, "/api/v1/ui/action", Some(tok), Some(body));

    // Tree: new-role button, name field, delete button with confirm.
    let (st, tree) = send_json(&app, Method::GET, "/api/v1/ui/tree?tab=roles", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let t = tree.to_string();
    assert!(t.contains("btn_role_new") && t.contains("+ 새 직무 추가"));
    assert!(t.contains("role_name:lead"));
    assert!(t.contains("btn_role_delete:lead"));
    assert!(t.contains("직무를 삭제할까요?"));
    assert!(!t.contains("designer=claude-opus-5-5/medium"));

    // role_mode=new renders the creation card.
    let (_, tree) = send_json(&app, Method::GET, "/api/v1/ui/tree?tab=roles&state=%7B%22role_mode%22%3A%22new%22%7D", Some(tok), None).await;
    let t_new = tree.to_string();
    assert!(t_new.contains("btn_role_create") && t_new.contains("role_new_key"), "creation card missing");

    // create_role
    let (st, r) = action(json!({
        "action": "create_role",
        "fields": {
            "role_new_key": "qa-bot", "role_new_name": "QA 봇", "role_new_program": "codex",
            "role_new_model": "m1", "role_new_effort": "high", "role_new_fallback": "",
            "role_new_duty": "test", "role_new_prompt": "# QA\n"
        },
        "tab": "roles",
        "state": { "role_mode": "new" }
    }))
    .await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(r["set_state"]["sel_role"], "qa-bot");
    let ck: Vec<&str> = r["clear_keys"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(ck.contains(&"role_mode") && ck.contains(&"role_new_key"));
    assert!(r["tree"].to_string().contains("role_form:qa-bot"));
    assert!(roles_dir.join("qa-bot.md").exists());

    // Duplicate create -> 409.
    let (st, _) = action(json!({ "action": "create_role", "fields": { "role_new_key": "qa-bot", "role_new_name": "x", "role_new_program": "claude" }, "tab": "roles" })).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // save_role with name
    let (st, r) = action(json!({
        "action": "save_role",
        "payload": { "key": "qa-bot" },
        "fields": { "role_name:qa-bot": "QA 로봇", "role_model:qa-bot": "m2" },
        "tab": "roles",
        "state": { "sel_role": "qa-bot" }
    }))
    .await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let (_, one) = send_json(&app, Method::GET, "/api/v1/roles/qa-bot", None, None).await;
    assert_eq!(one["name"], "QA 로봇");
    assert_eq!(one["model"], "m2");
    assert_eq!(one["program"], "codex");

    // delete_role
    let (st, r) = action(json!({ "action": "delete_role", "payload": { "key": "qa-bot" }, "tab": "roles", "state": { "sel_role": "qa-bot" } })).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let ck: Vec<&str> = r["clear_keys"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(ck.contains(&"sel_role") && ck.contains(&"role_name:qa-bot"));
    assert!(!r["tree"].to_string().contains("role_form:qa-bot"));
    assert!(!roles_dir.join("qa-bot.md").exists());
    let (st, _) = send_json(&app, Method::GET, "/api/v1/roles/qa-bot", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    drop(tmp);
}

#[tokio::test]
async fn hub_api_mock010_new_done_inbox_batch_ack() {
    let tok = "tok-m10";
    let (_tmp, app) = test_app(Some(tok)).await;
    let tree = |state: Value| {
        let app = app.clone();
        async move {
            let enc = urlencoding_simple(&serde_json::to_string(&state).unwrap());
            let (st, v) = send_json(
                &app,
                Method::GET,
                &format!("/api/v1/ui/tree?tab=issues&viewport=compact&state={enc}"),
                Some(tok),
                None,
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            serde_json::to_string(&v["body"]).unwrap()
        }
    };

    // 0 unacked closed issues: no inbox node at all (even if state says open).
    let s = tree(json!({ "issue_inbox_open": true })).await;
    assert!(!s.contains("m6_inbox") && !s.contains("m6_grp:new"));

    for id in [401, 402] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/issues",
            Some(tok),
            Some(json!({ "id": id, "title": format!("끝난 이슈 {id}") })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let (st, _) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/issues/{id}/todos"),
            Some(tok),
            Some(json!({ "text": "done work", "state": "done", "summary": "끝" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Collapsed (default): button only.
    let s = tree(json!({})).await;
    assert!(s.contains("방금 끝남 · 2건 확인 ▸"));
    assert!(!s.contains("\"pressed\":true"));
    assert!(!s.contains("m6_grp:new") && !s.contains("m6_nc:") && !s.contains("m6_pf:new"));

    // Expanded: header, ack-all button, one card per issue.
    let s = tree(json!({ "issue_inbox_open": true })).await;
    assert!(s.contains("방금 끝남 · 2건 확인 ▾"));
    assert!(s.contains("방금 끝남 2건 · 번호순"));
    assert!(s.contains("\"key\":\"m6_ack_all\"") && s.contains("모두 확인"));
    assert!(s.contains("m6_nc:401") && s.contains("m6_nc:402"));

    // Legacy fleet value `new` behaves like `all`.
    let s = tree(json!({ "issue_fleet": "new" })).await;
    assert!(s.contains("m6_inbox"));

    // Bad `ids` payloads are rejected.
    for payload in [json!({ "ids": [] }), json!({ "ids": "x" }), json!({})] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/ui/action",
            Some(tok),
            Some(json!({ "action": "ack_issue", "payload": payload, "tab": "issues", "viewport": "compact" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Single ack keeps the inbox state while another issue still waits.
    let (st, res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "ack_issue", "payload": { "id": 401 }, "tab": "issues", "viewport": "compact",
            "state": { "issue_inbox_open": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(res.get("clear_keys").is_none(), "no reset while another issue waits");
    assert!(serde_json::to_string(&res["tree"]["body"]).unwrap().contains("방금 끝남 · 1건 확인"));

    // Batch ack: all listed ids in one call; inbox vanishes and state resets.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues",
        Some(tok),
        Some(json!({ "id": 403, "title": "끝난 이슈 403" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/issues/403/todos",
        Some(tok),
        Some(json!({ "text": "done work", "state": "done", "summary": "끝" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, res) = send_json(
        &app,
        Method::POST,
        "/api/v1/ui/action",
        Some(tok),
        Some(json!({
            "action": "ack_issue", "payload": { "ids": [402, 403] }, "tab": "issues", "viewport": "compact",
            "state": { "issue_inbox_open": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["message"].as_str(), Some(""));
    assert!(res["clear_keys"].as_array().unwrap().iter().any(|k| k == "issue_inbox_open"));
    let body = serde_json::to_string(&res["tree"]["body"]).unwrap();
    assert!(!body.contains("m6_inbox") && !body.contains("m6_grp:new"));
}

#[tokio::test]
async fn hub_api_decision_log_shows_presented_options() {
    let tok = "dlog-opts-token";
    let (_tmp, app) = test_app(Some(tok)).await;

    async fn ask(app: &axum::Router, tok: &str, body: Value) -> i64 {
        let (st, q) = send_json(app, Method::POST, "/api/v1/questions", Some(tok), Some(body)).await;
        assert_eq!(st, StatusCode::CREATED);
        q["id"].as_i64().unwrap()
    }
    async fn answer(app: &axum::Router, tok: &str, qid: i64, body: Value) {
        let (st, _) = send_json(
            app,
            Method::POST,
            &format!("/api/v1/questions/{qid}/answer"),
            Some(tok),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    async fn log_tree(app: &axum::Router, tok: &str, search: &str) -> String {
        let state = serde_json::to_string(&json!({ "q_filter": "log", "q_search": search })).unwrap();
        let (st, tree) = send_json(
            app,
            Method::GET,
            &format!(
                "/api/v1/ui/tree?tab=questions&viewport=compact&state={}",
                urlencoding_simple(&state)
            ),
            Some(tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        serde_json::to_string(&tree["body"]).unwrap()
    }

    // 1. Single-part, 3 options, rec 1, choice 2
    let q1 = ask(
        &app,
        tok,
        json!({ "from": "wsl/t1", "text": "배포 방식", "opts": ["점진 배포", "한 번에 배포", "수동 승인 배포"], "rec": 1 }),
    )
    .await;
    answer(&app, tok, q1, json!({ "choice": 2, "by": "user" })).await;
    // 2. Multi-part
    let q2 = ask(
        &app,
        tok,
        json!({ "from": "wsl/t1", "text": "다중 결정", "parts": [
            { "id": "D1", "text": "밀도", "opts": ["간략", "자세히"], "rec": 1 },
            { "id": "D2", "text": "묶기", "opts": ["상태별", "프로젝트별"], "rec": 2 }
        ] }),
    )
    .await;
    answer(
        &app,
        tok,
        q2,
        json!({ "parts": { "D1": { "choice": 2 }, "D2": { "choice": 2 } }, "by": "user" }),
    )
    .await;
    // 3. Custom free text with options present
    let q3 = ask(&app, tok, json!({ "from": "wsl/t1", "text": "색상", "opts": ["빨강", "파랑"] })).await;
    answer(&app, tok, q3, json!({ "text": "초록으로 한다", "by": "user" })).await;
    // 4. No options
    let q4 = ask(&app, tok, json!({ "from": "wsl/t1", "text": "자유 질문", "opts": [] })).await;
    answer(&app, tok, q4, json!({ "text": "그냥 진행", "by": "user" })).await;

    let s = log_tree(&app, tok, "").await;

    // 1
    for k in ["m6_lr_opt:1:dim:rec", "m6_lr_opt:2:sel", "m6_lr_opt:3:dim"] {
        assert!(s.contains(&format!("\"key\":\"{k}\"")), "missing {k}: {s}");
    }
    for t in ["1. 점진 배포", "2. 한 번에 배포", "3. 수동 승인 배포"] {
        assert!(s.contains(t), "missing option text {t}: {s}");
    }
    let hit = log_tree(&app, tok, "수동 승인").await;
    assert!(
        hit.contains(&format!("\"key\":\"m6_lr:{q1}:0\"")),
        "search by unchosen option text must find row: {hit}"
    );

    // 2
    assert!(s.contains(&format!("\"key\":\"m6_lr:{q2}:0\"")) && s.contains(&format!("\"key\":\"m6_lr:{q2}:1\"")));
    assert!(s.contains("\"key\":\"m6_lr_opt:2:sel\"") && s.contains("\"key\":\"m6_lr_opt:1:dim:rec\""));
    assert!(s.contains("2. 자세히") && s.contains("2. 프로젝트별"));
    assert!(
        s.contains("\"key\":\"m6_lr_opt:2:sel:rec\""),
        "D2 chosen option 2 is also rec: {s}"
    );

    // 3: custom text -> no sel
    assert!(s.contains("초록으로 한다"));
    assert!(s.contains("1. 빨강") && s.contains("2. 파랑"));
    let q3_start = s.find(&format!("\"key\":\"m6_lr:{q3}:0\"")).expect("q3 row");
    let q3_end = s[q3_start + 1..].find("\"key\":\"m6_lr:").map_or(s.len(), |i| q3_start + 1 + i);
    let q3_seg = &s[q3_start..q3_end];
    assert!(q3_seg.contains("m6_lr_opt:1:dim") && q3_seg.contains("m6_lr_opt:2:dim"));
    assert!(!q3_seg.contains(":sel"), "custom answer must select no option: {q3_seg}");

    // 4: no opts -> no m6_lr_opts in that row
    let q4_start = s.find(&format!("\"key\":\"m6_lr:{q4}:0\"")).expect("q4 row");
    let q4_end = s[q4_start + 1..].find("\"key\":\"m6_lr:").map_or(s.len(), |i| q4_start + 1 + i);
    assert!(
        !s[q4_start..q4_end].contains("m6_lr_opts"),
        "row without options must not emit m6_lr_opts"
    );
}

#[tokio::test]
async fn hub_api_issues_ordered_stably_by_issue_number() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("order.db");
    let db_url = format!("sqlite://{}", db_path.display());
    let opts = SqliteConnectOptions::from_str(&db_url).unwrap().create_if_missing(true);
    let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts.clone()).await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0001_initial.sql")).execute(&pool).await.unwrap();

    // Open running issues: #301 has the NEWEST `updated_at` (fresh heartbeat), #303 the oldest.
    for (id, age_min) in [(301, 1), (302, 5), (303, 9)] {
        sqlx::query(&format!(
            "INSERT INTO issues (id, title, status, created_at, updated_at)
             VALUES ({id}, 'ORD-{id}', 'open', strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','-{age_min} minutes'))"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(&format!(
            "INSERT INTO todos (issue_id, n, text, agent, state, updated_at)
             VALUES ({id}, 1, 'work', 'herdr://wsl/t{id}', 'doing',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','-{age_min} minutes'))"
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    // Closed issues: lower id closed LATER, so timestamp order would put it first.
    for (id, age_min) in [(311, 30), (312, 20), (321, 30), (322, 20)] {
        sqlx::query(&format!(
            "INSERT INTO issues (id, title, status, created_at, updated_at, closed_at)
             VALUES ({id}, 'ORD-{id}', 'closed', strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','-{age_min} minutes'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','-{age_min} minutes'))"
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;

    let tok = "order-token";
    let db = HubDb::connect(db_path.to_str().unwrap()).await.unwrap();
    // Migration 4 acks pre-existing closed issues (-> 지난 이슈). Un-ack #321/#322 (-> 방금 끝남).
    let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
    sqlx::query("UPDATE issues SET acked_at = NULL WHERE id IN (321, 322)")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        Some(tok.to_string()),
        repo_policy_dir(),
    ));

    let tree = |viewport: &'static str, state: Value| {
        let app = app.clone();
        async move {
            let enc = urlencoding_simple(&serde_json::to_string(&state).unwrap());
            let (st, v) = send_json(
                &app,
                Method::GET,
                &format!("/api/v1/ui/tree?tab=issues&viewport={viewport}&state={enc}"),
                Some(tok),
                None,
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            serde_json::to_string(&v["body"]).unwrap()
        }
    };
    // Position of the first title occurrence; asserts strictly descending issue number.
    fn assert_desc(s: &str, ids: &[i64], ctx: &str) {
        let pos: Vec<usize> = ids
            .iter()
            .map(|id| s.find(&format!("ORD-{id}")).unwrap_or_else(|| panic!("{ctx}: ORD-{id} missing")))
            .collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{ctx}: order {ids:?} got positions {pos:?}");
    }

    // Default sort (번호 순) and explicit modes, compact + wide: #303 -> #302 -> #301.
    for viewport in ["compact", "wide"] {
        for state in [json!({}), json!({ "issue_sort": "no" }), json!({ "issue_sort": "proj" }), json!({ "issue_sort": "urg" })] {
            let s = tree(viewport, state.clone()).await;
            assert_desc(&s, &[303, 302, 301], &format!("{viewport} {state}"));
        }
    }
    // Default option is 번호 순 and listed first.
    let s = tree("compact", json!({ "issue_drawer": true })).await;
    assert!(s.contains("\"value\":\"no\"") && s.find("\"value\":\"no\"") < s.find("\"value\":\"urg\""));
    // `act` stays timestamp-driven: newest `updated_at` (#301) first.
    let s = tree("compact", json!({ "issue_sort": "act" })).await;
    assert_desc(&s, &[301, 302, 303], "compact act");

    // 방금 끝남 (inbox open) and 지난 이슈 order by issue number descending.
    let s = tree("compact", json!({ "issue_inbox_open": true, "issue_past": true })).await;
    assert_desc(&s, &[322, 321], "new inbox");
    assert_desc(&s, &[312, 311], "past list");
}
