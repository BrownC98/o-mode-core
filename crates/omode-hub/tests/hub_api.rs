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
