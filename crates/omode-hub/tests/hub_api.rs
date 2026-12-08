use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use omode_hub::{AppState, HubDb, build_router};
use serde_json::{Value, json};
use tempfile::TempDir;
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
    let app = build_router(AppState {
        db,
        data_dir: tmp.path().display().to_string(),
        token: None,
        policy_dir: repo_policy_dir(),
    });

    // Health
    let (st, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["ok"], true);
    assert_eq!(health["db"], "ok");
    assert_eq!(health["journal_mode"], "wal");
    assert_eq!(health["foreign_keys"], true);
    assert_eq!(health["schema_version"], 1);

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
    let app = build_router(AppState {
        db,
        data_dir: "/tmp".into(),
        token: Some("test-hub-secret".into()),
        policy_dir: repo_policy_dir(),
    });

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

    // Stage 3 routes also require Bearer token
    for (method, path, body) in [
        (Method::GET, "/api/v1/status", None),
        (Method::GET, "/api/v1/cross-view", None),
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
    let app = build_router(AppState {
        db,
        data_dir: tmp.path().display().to_string(),
        token: None,
        policy_dir: repo_policy_dir(),
    });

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
    let app = build_router(AppState {
        db,
        data_dir: dir.path().display().to_string(),
        token: None,
        policy_dir: repo_policy_dir(),
    });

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
    let app = build_router(AppState {
        db,
        data_dir: tmp.path().display().to_string(),
        token: None,
        policy_dir: repo_policy_dir(),
    });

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
