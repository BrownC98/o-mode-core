use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use omode_cli::hub::HubClient;
use omode_cli::migrate::{MigrateMode, run_migrate};
use omode_cli::public_check::{load_extra_denylist, scan_directory};
use omode_cli::sync::{SyncMode, run_sync};
use omode_common::{
    HandoffRequest, TodoEvidence, TodoLiveness, TodoProgressRequest, TodoStepPatch,
    UpsertAgentRequest,
};
use omode_hub::{AppState, HubDb, build_router};
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[tokio::test]
async fn sync_dry_run_apply_with_backup_and_zero_drift_check() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    // Herdr fixture
    let herdr_roles = dir.join("herdr").join("roles");
    fs::create_dir_all(&herdr_roles).unwrap();
    fs::write(
        herdr_roles.join("planner.md"),
        "---\nname: 기획자\nprogram: cursor\nmodel: claude-opus-5-5\n---\nold\n",
    )
    .unwrap();
    let herdr_programs = dir.join("herdr").join("programs.json");
    fs::write(
        &herdr_programs,
        json!({
            "programs": {
                "grok": { "name": "Grok Build", "run": ["grok", "--always-approve"] },
                "cursor": { "name": "Cursor", "run": ["cursor-agent", "--force"] }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Paseo fixture
    let paseo_plugin = dir.join("paseo").join("plugin");
    fs::create_dir_all(paseo_plugin.join("docs").join("roles")).unwrap();
    fs::create_dir_all(paseo_plugin.join("agent").join("roles")).unwrap();
    fs::write(
        paseo_plugin.join("docs").join("roles").join("profiles.json"),
        json!([{
            "name": "기획자",
            "provider": "cursor",
            "model": "claude-opus-5-5",
            "ids": { "WIN": "win-p", "WSL": "wsl-p" }
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        paseo_plugin
            .join("docs")
            .join("roles")
            .join("baton-switch.json"),
        json!({ "cursorProfile": "Cursor", "switchTemplate": "custom-template", "skip": [] })
            .to_string(),
    )
    .unwrap();
    let paseo_cfg = dir.join("paseo").join("home").join("config.json");
    fs::create_dir_all(paseo_cfg.parent().unwrap()).unwrap();
    fs::write(
        &paseo_cfg,
        json!({ "daemon": { "agentProfiles": [] }, "agents": { "providers": {} } }).to_string(),
    )
    .unwrap();

    // Loom SQLite fixture
    let loom_db = dir.join("loom").join("loom.db");
    fs::create_dir_all(loom_db.parent().unwrap()).unwrap();
    {
        let opts = SqliteConnectOptions::new()
            .filename(&loom_db)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE settings (id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO settings (id, value) VALUES (1, ?)")
            .bind(json!({ "theme": "system", "alwaysOn": { "oMode": true } }).to_string())
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    // Orca fixture
    let orca_dir = dir.join("orca");
    fs::create_dir_all(orca_dir.join("src")).unwrap();
    fs::create_dir_all(orca_dir.join("roles")).unwrap();
    fs::write(orca_dir.join("src").join("jobs.ts"), "export const jobs = {};\n").unwrap();

    let cfg_path = dir.join("local.json");
    fs::write(
        &cfg_path,
        json!({
            "backupDir": dir.join("backups").display().to_string(),
            "roleOverrides": {
                "worker-easy": { "program": "omp", "model": "fast-model", "effort": "high" }
            },
            "targets": {
                "herdr": {
                    "enabled": true,
                    "rolesDir": herdr_roles.display().to_string(),
                    "programsJson": herdr_programs.display().to_string()
                },
                "paseo": {
                    "enabled": true,
                    "pluginDir": paseo_plugin.display().to_string(),
                    "configs": [{
                        "host": "WSL",
                        "configPath": paseo_cfg.display().to_string(),
                        "grokCommand": ["grok", "agent", "stdio"]
                    }]
                },
                "loom": {
                    "enabled": true,
                    "dbPath": loom_db.display().to_string(),
                    "includeDesigner": true
                },
                "orca": {
                    "enabled": true,
                    "pluginDir": orca_dir.display().to_string()
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let cfg_str = cfg_path.to_str().unwrap();

    // 1. Dry-run detects drift without writing
    let dry = run_sync(&repo_root(), Some(cfg_str), SyncMode::DryRun, None)
        .await
        .unwrap();
    assert!(dry.changed_count > 0);
    assert!(dry.backup_root.is_none());
    assert!(
        fs::read_to_string(herdr_roles.join("planner.md"))
            .unwrap()
            .contains("program: cursor")
    );

    // 2. Check fails before apply
    let check_before = run_sync(&repo_root(), Some(cfg_str), SyncMode::Check, None)
        .await
        .unwrap();
    assert!(!check_before.ok);

    // 3. Apply writes all targets and backs up existing files
    let applied = run_sync(&repo_root(), Some(cfg_str), SyncMode::Apply, None)
        .await
        .unwrap();
    assert!(applied.ok);
    assert!(PathBuf::from(applied.backup_root.as_ref().unwrap()).exists());

    // Verify Herdr
    let hp = fs::read_to_string(herdr_roles.join("planner.md")).unwrap();
    assert!(hp.contains("program: claude") && hp.contains("model: claude-opus-5-5") && hp.contains("effort: medium"));
    let hd = fs::read_to_string(herdr_roles.join("designer.md")).unwrap();
    assert!(hd.contains("program: claude") && hd.contains("model: claude-opus-5-5") && hd.contains("effort: medium"));
    let herdr_intro = fs::read_to_string(herdr_roles.parent().unwrap().join("intro.md")).unwrap();
    assert!(herdr_intro.contains("{{role}}") && herdr_intro.contains("Raptor-3:"));
    let progs: Value = serde_json::from_str(&fs::read_to_string(&herdr_programs).unwrap()).unwrap();
    assert_eq!(progs["programs"]["cursor"]["run"], json!(["grok", "--always-approve"]));

    // Verify Paseo
    let paseo_intro = fs::read_to_string(paseo_plugin.join("agent/intro.md")).unwrap();
    assert_eq!(paseo_intro, herdr_intro);
    let profiles: Value = serde_json::from_str(
        &fs::read_to_string(paseo_plugin.join("docs/roles/profiles.json")).unwrap(),
    )
    .unwrap();
    let planner = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "기획자")
        .unwrap();
    assert_eq!(planner["provider"], "claude");
    assert_eq!(planner["ids"], json!({ "WIN": "win-p", "WSL": "wsl-p" }));

    let baton: Value = serde_json::from_str(
        &fs::read_to_string(paseo_plugin.join("docs/roles/baton-switch.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(baton["targetProvider"], "grok");
    assert_eq!(baton["switchTemplate"], "custom-template");

    let pcfg: Value = serde_json::from_str(&fs::read_to_string(&paseo_cfg).unwrap()).unwrap();
    assert!(pcfg["agents"]["providers"]["grok"].is_object());
    assert!(
        pcfg["daemon"]["agentProfiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Grok Build" && p["provider"] == "grok")
    );

    // Verify Loom SQLite
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&loom_db).read_only(true))
        .await
        .unwrap();
    let (raw,): (String,) = sqlx::query_as("SELECT value FROM settings WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    let loom_settings: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(loom_settings["theme"], "system");
    assert_eq!(loom_settings["alwaysOn"]["oMode"], true);
    let roles = loom_settings["roles"].as_array().unwrap();
    assert!(roles.iter().find(|r| r["name"] == "총괄").unwrap()["agent"].is_null());
    assert_eq!(roles.iter().find(|r| r["name"] == "코디").unwrap()["model"], "claude-opus-5-5");
    assert_eq!(roles.iter().find(|r| r["name"] == "디자이너").unwrap()["model"], "claude-opus-5-5");

    // Verify Orca
    let orca_jobs = fs::read_to_string(orca_dir.join("src/jobs.ts")).unwrap();
    assert!(orca_jobs.contains("planner: { program: 'claude', model: 'claude-opus-5-5', effort: 'medium' }"));
    assert!(orca_jobs.contains("designer: { program: 'claude', model: 'claude-opus-5-5', effort: 'medium' }"));

    // 4. Check passes with 0 drift
    let check_after = run_sync(&repo_root(), Some(cfg_str), SyncMode::Check, None)
        .await
        .unwrap();
    assert!(check_after.ok);
    assert_eq!(check_after.changed_count, 0);
}

#[tokio::test]
async fn sync_projects_policy_intro_to_herdr_and_paseo_agent_intro_md() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    let herdr_agent = dir.join("herdr").join("agent");
    let herdr_roles = herdr_agent.join("roles");
    fs::create_dir_all(&herdr_roles).unwrap();
    fs::write(herdr_agent.join("intro.md"), "old herdr intro\n").unwrap();

    let paseo_plugin = dir.join("paseo").join("plugin");
    fs::create_dir_all(paseo_plugin.join("agent").join("roles")).unwrap();
    fs::create_dir_all(paseo_plugin.join("docs").join("roles")).unwrap();
    fs::write(paseo_plugin.join("agent").join("intro.md"), "old paseo intro\n").unwrap();

    let cfg_path = dir.join("local.json");
    fs::write(
        &cfg_path,
        json!({
            "backupDir": dir.join("backups").display().to_string(),
            "targets": {
                "herdr": {
                    "enabled": true,
                    "rolesDir": herdr_roles.display().to_string()
                },
                "paseo": {
                    "enabled": true,
                    "pluginDir": paseo_plugin.display().to_string()
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let cfg_str = cfg_path.to_str().unwrap();

    let expected = fs::read_to_string(repo_root().join("policy").join("intro.md")).unwrap();

    // Apply projects policy/intro.md to both Herdr agent/intro.md and Paseo agent/intro.md
    let applied = run_sync(&repo_root(), Some(cfg_str), SyncMode::Apply, None)
        .await
        .unwrap();
    assert!(applied.ok);
    assert!(
        applied
            .results
            .iter()
            .any(|r| r.adapter == "herdr" && r.label == "herdr agent/intro.md" && r.applied)
    );
    assert!(
        applied
            .results
            .iter()
            .any(|r| r.adapter == "paseo" && r.label == "paseo agent/intro.md" && r.applied)
    );

    let got_herdr = fs::read_to_string(herdr_agent.join("intro.md")).unwrap();
    let got_paseo = fs::read_to_string(paseo_plugin.join("agent").join("intro.md")).unwrap();
    assert_eq!(got_herdr, expected);
    assert_eq!(got_paseo, expected);
    for ph in [
        "{{role}}",
        "{{up}}",
        "{{skill_path}}",
        "{{omode_cmd}}",
        "{{hc_cmd}}",
        "{{wsl_note}}",
    ] {
        assert!(got_herdr.contains(ph), "herdr intro missing {ph}");
        assert!(got_paseo.contains(ph), "paseo intro missing {ph}");
    }

    // Check passes with 0 drift
    let chk = run_sync(&repo_root(), Some(cfg_str), SyncMode::Check, None)
        .await
        .unwrap();
    assert!(chk.ok);
    assert_eq!(chk.changed_count, 0);

    // Backup restore restores both agent/intro.md files
    let backup_id = PathBuf::from(applied.backup_root.as_ref().unwrap())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let restored = omode_cli::sync::restore_backup(Some(cfg_str), &backup_id)
        .await
        .unwrap();
    assert!(restored.ok);
    assert_eq!(
        fs::read_to_string(herdr_agent.join("intro.md")).unwrap(),
        "old herdr intro\n"
    );
    assert_eq!(
        fs::read_to_string(paseo_plugin.join("agent").join("intro.md")).unwrap(),
        "old paseo intro\n"
    );
}

#[tokio::test]
async fn migrate_dry_run_apply_verify_and_idempotent_reapply() {
    let tmp = TempDir::new().unwrap();
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();

    fs::write(
        state_dir.join("issues.json"),
        json!({
            "next": 4,
            "items": [{
                "id": 3,
                "title": "Rust migration test",
                "status": "open",
                "by": "t1",
                "created": "2026-12-08T00:00:00.000Z",
                "updated": "2026-12-08T00:10:00.000Z",
                "allDone": false,
                "customExtra": "preserved",
                "todos": [
                    { "n": 1, "text": "Read state", "agent": "wsl/t2", "state": "done", "updated": "2026-12-08T00:05:00.000Z" },
                    { "n": 2, "text": "Verify export", "agent": "wsl/t2", "state": "doing", "updated": "2026-12-08T00:10:00.000Z" }
                ]
            }]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        state_dir.join("questions.json"),
        json!({
            "next": 2,
            "items": [{
                "id": 1,
                "status": "open",
                "created": "2026-12-08T00:02:00.000Z",
                "from": "wsl/t2",
                "text": "Proceed?",
                "opts": ["Yes", "No"],
                "rec": 1,
                "issue": 3,
                "todo": 2,
                "doc": null,
                "docs": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        state_dir.join("docs.json"),
        json!({
            "items": [{
                "path": "docs/MOCK-001.html",
                "id": "MOCK-001",
                "kind": "mockup",
                "title": "Sample Mockup",
                "state": "open",
                "version": 1,
                "open": ["D1"],
                "checked": true,
                "owner": "t1",
                "created": "2026-12-08T00:01:00.000Z",
                "updated": "2026-12-08T00:02:00.000Z",
                "lastAnswer": { "at": "2026-12-08T00:03:00.000Z", "to": "t1", "text": "D1: 1" }
            }]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        state_dir.join("baton.json"),
        json!({
            "on": true,
            "models": { "program": "grok" },
            "rules": { "claude": { "to": "grok" } },
            "log": [
                { "at": "2026-12-08T00:04:00.000Z", "from": "t1", "to": "t2", "kind": "claude", "model": "gemini-4-neon", "reason": "limit" },
                { "from": "t2", "to": "t3", "kind": "codex", "reason": "no-at-idempotency" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        state_dir.join("inquiry-intake.json"),
        json!({
            "enabled": true,
            "mode": "webhook",
            "seen": { "42": { "status": "dispatched", "at": "2026-12-08T00:05:00.000Z", "oIssue": 3 } }
        })
        .to_string(),
    )
    .unwrap();

    // Start ephemeral Hub HTTP server
    let db = HubDb::connect(tmp.path().join("hub.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(AppState::new(
        db.clone(),
        tmp.path().display().to_string(),
        None,
        repo_root().join("policy"),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let hub_url = format!("http://{addr}");
    let sd_str = state_dir.to_str().unwrap();

    // 1. Dry-run
    let dry = run_migrate(MigrateMode::DryRun, Some(sd_str), None, &hub_url, None)
        .await
        .unwrap();
    assert!(dry.ok);
    assert_eq!(dry.source_counts.issues, 1);
    assert_eq!(dry.source_counts.todos, 2);
    assert_eq!(db.get_counts().await.unwrap().issues, 0);

    // 2. Apply #1
    let app1 = run_migrate(MigrateMode::Apply, Some(sd_str), None, &hub_url, None)
        .await
        .unwrap();
    assert!(app1.ok);
    let c1 = app1.hub_counts.unwrap();
    assert_eq!(c1.issues, 1);
    assert_eq!(c1.todos, 2);
    assert_eq!(c1.doc_answers, 1);
    assert_eq!(c1.baton_log, 2);
    assert_eq!(c1.inquiries_seen, 1);

    // 3. Verify
    let ver1 = run_migrate(MigrateMode::Verify, Some(sd_str), None, &hub_url, None)
        .await
        .unwrap();
    assert!(ver1.ok, "diffs: {:?}", ver1.diffs);
    assert_eq!(ver1.diff_count, Some(0));

    // 4. Apply #2 (idempotent — zero duplicates, including baton entry without 'at')
    let app2 = run_migrate(MigrateMode::Apply, Some(sd_str), None, &hub_url, None)
        .await
        .unwrap();
    assert!(app2.ok);
    let c2 = app2.hub_counts.unwrap();
    assert_eq!(c2.issues, 1);
    assert_eq!(c2.todos, 2);
    assert_eq!(c2.questions, 1);
    assert_eq!(c2.docs, 1);
    assert_eq!(c2.doc_answers, 1);
    assert_eq!(c2.baton_log, 2);
    assert_eq!(c2.inquiries_seen, 1);

    // P1-5 regression: HubClient percent-encodes '#3' and 'docs/MOCK-001.html'
    let client = omode_cli::hub::HubClient::new(&hub_url, None).unwrap();
    let got_issue = client.get_issue("#3").await.unwrap();
    assert_eq!(got_issue["id"], 3);
    assert_eq!(got_issue["customExtra"], "preserved");
    let got_doc = client.get_doc("docs/MOCK-001.html").await.unwrap();
    assert_eq!(got_doc["id"], "MOCK-001");

    // P2-6 regression: empty state-dir must error
    let empty_dir = TempDir::new().unwrap();
    let err = run_migrate(
        MigrateMode::DryRun,
        Some(empty_dir.path().to_str().unwrap()),
        None,
        &hub_url,
        None,
    )
    .await;
    assert!(err.is_err());

    server_handle.abort();
}

#[tokio::test]
async fn sync_rejects_invalid_target_overrides_unknown_only_and_preserves_custom_paseo_profiles() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let herdr_roles = root.join("herdr-roles");
    let paseo_cfg_path = root.join("paseo-config.json");
    let backup_dir = root.join("backups");

    // Seed Paseo config with a custom unmanaged profile
    fs::write(
        &paseo_cfg_path,
        serde_json::to_string_pretty(&json!({
            "daemon": {
                "agentProfiles": [
                    { "id": "custom-user-profile", "name": "My Custom Profile", "provider": "codex", "model": "custom" }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Valid config preserves unmanaged custom Paseo profile
    let cfg_ok = root.join("local-ok.json");
    fs::write(
        &cfg_ok,
        serde_json::to_string_pretty(&json!({
            "backupDir": backup_dir,
            "targets": {
                "paseo": {
                    "enabled": true,
                    "configs": [{ "host": "WSL", "configPath": paseo_cfg_path }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let only_paseo: HashSet<String> = ["paseo".to_string()].into_iter().collect();
    let rep = run_sync(
        &repo_root(),
        Some(cfg_ok.to_str().unwrap()),
        SyncMode::Apply,
        Some(&only_paseo),
    )
    .await
    .unwrap();
    assert!(rep.ok);
    let after_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&paseo_cfg_path).unwrap()).unwrap();
    let profiles = after_cfg["daemon"]["agentProfiles"].as_array().unwrap();
    assert!(
        profiles
            .iter()
            .any(|p| p["id"] == "custom-user-profile" && p["name"] == "My Custom Profile"),
        "custom unmanaged Paseo profile must be preserved"
    );

    // 2. Unknown --only adapter name must fail
    let bad_only: HashSet<String> = ["nonexistent".to_string()].into_iter().collect();
    assert!(
        run_sync(
            &repo_root(),
            Some(cfg_ok.to_str().unwrap()),
            SyncMode::DryRun,
            Some(&bad_only),
        )
        .await
        .is_err()
    );

    // 3. Target-level roleOverrides with any Grok model pass (role models are free)
    let cfg_free = root.join("local-free.json");
    fs::write(
        &cfg_free,
        serde_json::to_string_pretty(&json!({
            "backupDir": backup_dir,
            "targets": {
                "herdr": {
                    "enabled": true,
                    "rolesDir": herdr_roles,
                    "roleOverrides": {
                        "lead": { "program": "grok", "model": "wrong-model", "effort": "high" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let only_herdr: HashSet<String> = ["herdr".to_string()].into_iter().collect();
    assert!(
        run_sync(
            &repo_root(),
            Some(cfg_free.to_str().unwrap()),
            SyncMode::DryRun,
            Some(&only_herdr),
        )
        .await
        .is_ok()
    );
}

#[test]
fn public_check_detects_all_secret_and_pii_categories() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    let fake_token = format!("gho_{}", "A".repeat(28));
    let fake_ip = ["192", "168", "1", "42"].join(".");
    let fake_unix = format!("/{}/alice/secret", "home");
    let fake_win = format!("C:\\{}\\bob\\docs", "Users");
    let fake_email = format!("{}@company.internal", "alice");
    let fake_internal = format!("corp-{}", "secret-hub");

    fs::write(
        dir.join("leak.txt"),
        format!("{fake_token}\n{fake_ip}\n{fake_unix}\n{fake_win}\n{fake_email}\n{fake_internal}\n"),
    )
    .unwrap();
    fs::write(dir.join("local.json"), "{}\n").unwrap();
    fs::write(dir.join("dev.local.json"), "{}\n").unwrap();
    fs::create_dir_all(dir.join("backups")).unwrap();
    fs::write(dir.join("backups").join("old.json"), "{}\n").unwrap();
    fs::write(dir.join("sample.db"), "sqlite-placeholder\n").unwrap();

    let deny_file = dir.join("deny.txt");
    fs::write(&deny_file, format!("# comment\n{fake_internal}\n")).unwrap();
    let extra = load_extra_denylist(Some(&deny_file));

    let report = scan_directory(dir, &extra);
    let rules: HashSet<&str> = report.findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(rules.contains("api-token"));
    assert!(rules.contains("non-loopback-ipv4"));
    assert!(rules.contains("unix-home-path"));
    assert!(rules.contains("windows-home-path"));
    assert!(rules.contains("email-address"));
    assert!(rules.contains("forbidden-filename"));
    assert!(rules.contains("local-denylist"));
}

#[test]
fn repo_passes_public_safety_scan_with_zero_findings() {
    let extra = load_extra_denylist(None);
    let report = scan_directory(&repo_root(), &extra);
    assert!(
        report.findings.is_empty(),
        "public-safe findings: {:?}",
        report.findings
    );
}

#[tokio::test]
async fn hub_client_stage3_status_cross_view_agents_and_handoff() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect(tmp.path().join("cli-stage3.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(
        AppState::new(
            db,
            tmp.path().display().to_string(),
            Some("stage3-cli-token".into()),
            repo_root().join("policy"),
        )
        .with_require_read_auth(true),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = HubClient::new(&format!("http://{addr}"), Some("stage3-cli-token")).unwrap();

    // Register agents across all 4 runtimes with full metadata
    let herdr_agent = client
        .register_agent(&UpsertAgentRequest {
            uri: "herdr://wsl/t12".into(),
            address: Some("wsl/t12".into()),
            role: Some("lead".into()),
            program: Some("grok".into()),
            model: Some("gemini-4-neon".into()),
            effort: Some("high".into()),
            status: Some("active".into()),
            project: Some("o-mode-core".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(herdr_agent.runtime, "herdr");
    assert_eq!(herdr_agent.model.as_deref(), Some("gemini-4-neon"));

    let paseo_agent = client
        .register_agent(&UpsertAgentRequest {
            uri: "paseo://wsl/a1".into(),
            role: Some("worker-mid".into()),
            program: Some("codex".into()),
            status: Some("active".into()),
            parent_uri: Some("herdr://wsl/t12".into()),
            project: Some("o-mode-core".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(paseo_agent.parent_uri.as_deref(), Some("herdr://wsl/t12"));

    let _ = client
        .register_agent(&UpsertAgentRequest {
            uri: "loom://n1".into(),
            role: Some("planner".into()),
            program: Some("grok".into()),
            status: Some("idle".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = client
        .register_agent(&UpsertAgentRequest {
            uri: "orca://ws/wt-1".into(),
            role: Some("reviewer".into()),
            program: Some("codex".into()),
            status: Some("active".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    // Create issue + todo + question
    let issue = client
        .create_issue("CLI Stage 3 Integration", Some("herdr://wsl/t12"))
        .await
        .unwrap();
    let iid = issue["id"].as_i64().unwrap();
    let _ = client
        .add_todo(&iid.to_string(), "Run cross-runtime handoff", Some("paseo://wsl/a1"))
        .await
        .unwrap();
    let _ = client
        .create_question("Ready for handoff?", Some("paseo://wsl/a1"), vec!["Yes".into(), "No".into()], Some(1))
        .await
        .unwrap();

    // 1. hub status
    let status = client.status().await.unwrap();
    assert!(status.ok);
    assert_eq!(status.open.issues, 1);
    assert_eq!(status.open.todos, 1);
    assert_eq!(status.open.questions, 1);
    assert_eq!(status.runtimes["herdr"].active, 1);
    assert_eq!(status.runtimes["paseo"].active, 1);
    assert_eq!(status.runtimes["loom"].total, 1);
    assert_eq!(status.runtimes["loom"].active, 0);
    assert_eq!(status.runtimes["orca"].active, 1);

    // 2. hub cross-view (unfiltered and filtered by runtime/status/project)
    let all_view = client.cross_view(None, None, None).await.unwrap();
    assert_eq!(all_view.open_issues.len(), 1);
    assert!(all_view.open_issues[0].agent_uris.contains(&"paseo://wsl/a1".to_string()));
    assert_eq!(all_view.agents_by_runtime.len(), 4);

    let empty_filter_view = client
        .cross_view(Some(""), Some(""), Some(""))
        .await
        .unwrap();
    assert_eq!(empty_filter_view.agents_by_runtime.len(), 4);

    let orca_view = client.cross_view(Some("orca"), None, None).await.unwrap();
    assert_eq!(orca_view.runtime.as_deref(), Some("orca"));
    assert_eq!(orca_view.agents_by_runtime["orca"].len(), 1);
    assert!(orca_view.open_issues.is_empty());

    let filtered_view = client
        .cross_view(Some("PASEO"), Some("ACTIVE"), Some("o-mode-core"))
        .await
        .unwrap();
    assert_eq!(filtered_view.runtime.as_deref(), Some("paseo"));
    assert_eq!(filtered_view.agents_by_runtime["paseo"].len(), 1);
    assert_eq!(filtered_view.agents_by_runtime["paseo"][0].uri, "paseo://wsl/a1");

    let idle_view = client.cross_view(None, Some("idle"), None).await.unwrap();
    assert_eq!(idle_view.agents_by_runtime["herdr"].len(), 0);
    assert_eq!(idle_view.agents_by_runtime["paseo"].len(), 0);
    assert_eq!(idle_view.agents_by_runtime["loom"].len(), 1);
    assert_eq!(idle_view.agents_by_runtime["loom"][0].uri, "loom://n1");
    assert_eq!(idle_view.agents_by_runtime["orca"].len(), 0);

    let project_view = client
        .cross_view(None, None, Some("o-mode-core"))
        .await
        .unwrap();
    assert_eq!(project_view.agents_by_runtime["herdr"].len(), 1);
    assert_eq!(project_view.agents_by_runtime["paseo"].len(), 1);
    assert_eq!(project_view.agents_by_runtime["loom"].len(), 0);
    assert_eq!(project_view.agents_by_runtime["orca"].len(), 0);

    // 2b. hub agents list (case-insensitive runtime + status + project)
    let upper_paseo = client
        .list_agents(Some("PASEO"), None, None)
        .await
        .unwrap();
    assert_eq!(upper_paseo["items"].as_array().unwrap().len(), 1);
    assert_eq!(upper_paseo["items"][0]["uri"], "paseo://wsl/a1");

    let proj_agents = client
        .list_agents(None, Some("active"), Some("o-mode-core"))
        .await
        .unwrap();
    assert_eq!(proj_agents["items"].as_array().unwrap().len(), 2);

    // 3. hub agents get (resolve)
    let resolved_before = client.resolve_agent("paseo://wsl/a1").await.unwrap();
    assert!(resolved_before.registered);
    assert_eq!(resolved_before.parsed.scope.as_deref(), Some("wsl"));
    assert_eq!(resolved_before.parsed.target, "a1");
    assert_eq!(resolved_before.assigned_todos.len(), 1);
    assert_eq!(resolved_before.open_questions.len(), 1);

    // 4. hub handoff
    let ho = client
        .handoff(&HandoffRequest {
            from_uri: "paseo://wsl/a1".into(),
            to_uri: "orca://ws/wt-1".into(),
            issue_id: Some(iid),
            todo_id: Some(1),
            note: Some("Review in Orca".into()),
        })
        .await
        .unwrap();
    assert!(ho.ok);
    assert!(ho.cross_runtime);
    assert!(ho.todo_reassigned);
    assert_eq!(ho.todo.as_ref().unwrap().todo.agent.as_deref(), Some("orca://ws/wt-1"));

    // Verify via resolve_agent and cross_view(Some("orca"), None, None)
    let resolved_paseo = client.resolve_agent("paseo://wsl/a1").await.unwrap();
    assert!(resolved_paseo.assigned_todos.is_empty());
    let resolved_orca = client.resolve_agent("orca://ws/wt-1").await.unwrap();
    assert_eq!(resolved_orca.assigned_todos.len(), 1);
    let orca_view_after = client.cross_view(Some("orca"), None, None).await.unwrap();
    assert_eq!(orca_view_after.open_issues.len(), 1);

    // Cleanup agent delete
    let del = client.delete_agent("loom://n1").await.unwrap();
    assert_eq!(del["deleted"], true);

    server_handle.abort();
}

#[tokio::test]
async fn hub_client_and_cli_tracking_and_todo_progress_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let db = HubDb::connect(tmp.path().join("cli-tracking.db").to_str().unwrap())
        .await
        .unwrap();
    let app = build_router(AppState::new(
        db,
        tmp.path().display().to_string(),
        None,
        repo_root().join("policy"),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let hub_url = format!("http://{addr}");
    let client = HubClient::new(&hub_url, None).unwrap();

    // Register active worker + active untracked worker
    client
        .register_agent(&UpsertAgentRequest {
            uri: "herdr://wsl/t10".into(),
            role: Some("worker-mid".into()),
            status: Some("active".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .register_agent(&UpsertAgentRequest {
            uri: "herdr://wsl/t11".into(),
            role: Some("worker-easy".into()),
            status: Some("active".into()),
            ..Default::default()
        })
        .await
        .unwrap();

    // Create issue + 2 todos
    let issue = client
        .create_issue("CLI Tracking E2E", Some("herdr://t101"))
        .await
        .unwrap();
    let iid = issue["id"].as_i64().unwrap();
    client
        .add_todo(&iid.to_string(), "Implement API", Some("herdr://wsl/t10"))
        .await
        .unwrap();
    client
        .add_todo(&iid.to_string(), "Write docs", None)
        .await
        .unwrap();
    client
        .update_todo_state(&iid.to_string(), "1", "doing")
        .await
        .unwrap();

    // Update progress via HubClient::todo_progress
    let updated = client
        .todo_progress(
            &iid.to_string(),
            "1",
            &TodoProgressRequest {
                phase: Some("testing".into()),
                progress_note: Some("Running cargo test".into()),
                steps: Some(vec![
                    TodoStepPatch {
                        text: Some("Migration".into()),
                        done: Some(true),
                        ..Default::default()
                    },
                    TodoStepPatch {
                        text: Some("Integration tests".into()),
                        done: Some(false),
                        ..Default::default()
                    },
                ]),
                evidence: Some(TodoEvidence {
                    branch: Some("main".into()),
                    commit: Some("abc1234".into()),
                    tests: Some("18/18 PASS".into()),
                    files_changed: Some(4),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.todo.phase.as_deref(), Some("testing"));
    assert_eq!(updated.todo.liveness, Some(TodoLiveness::Active));
    assert_eq!(updated.todo.steps.as_ref().unwrap().len(), 2);

    // Verify tracking overview
    let tr = client.tracking(Some("open"), Some(300)).await.unwrap();
    assert_eq!(tr.summary.working_count, 1);
    assert_eq!(tr.summary.remaining_count, 1);
    assert_eq!(tr.summary.done_count, 0);
    assert_eq!(tr.untracked_agents.len(), 1);
    assert_eq!(tr.untracked_agents[0].uri, "herdr://wsl/t11");

    // Verify compiled omode-core CLI binary commands against live ephemeral hub
    let bin = env!("CARGO_BIN_EXE_omode-core");
    let prog_out = tokio::process::Command::new(bin)
        .args([
            "hub",
            "--hub",
            &hub_url,
            "todos",
            "progress",
            &iid.to_string(),
            "1",
            "--step-done",
            "s2",
            "--note",
            "All tests green",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        prog_out.status.success(),
        "progress stderr: {}",
        String::from_utf8_lossy(&prog_out.stderr)
    );
    let prog_json: Value = serde_json::from_slice(&prog_out.stdout).unwrap();
    assert_eq!(prog_json["steps"][1]["done"], true);
    assert_eq!(prog_json["progress_note"], "All tests green");

    let done_out = tokio::process::Command::new(bin)
        .args([
            "hub",
            "--hub",
            &hub_url,
            "todos",
            "done",
            &iid.to_string(),
            "1",
            "--summary",
            "Implemented tracking API",
            "--commit",
            "def5678",
            "--tests",
            "25/25 PASS",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        done_out.status.success(),
        "done stderr: {}",
        String::from_utf8_lossy(&done_out.stderr)
    );
    let done_json: Value = serde_json::from_slice(&done_out.stdout).unwrap();
    assert_eq!(done_json["state"], "done");
    assert_eq!(done_json["liveness"], "completed");
    assert_eq!(done_json["summary"], "Implemented tracking API");
    assert_eq!(done_json["evidence"]["commit"], "def5678");

    let track_out = tokio::process::Command::new(bin)
        .args(["hub", "--hub", &hub_url, "tracking", "--all", "--json"])
        .output()
        .await
        .unwrap();
    assert!(
        track_out.status.success(),
        "tracking stderr: {}",
        String::from_utf8_lossy(&track_out.stderr)
    );
    let track_json: Value = serde_json::from_slice(&track_out.stdout).unwrap();
    assert_eq!(track_json["summary"]["done_count"], 1);
    assert_eq!(track_json["summary"]["remaining_count"], 1);

    server_handle.abort();
}
