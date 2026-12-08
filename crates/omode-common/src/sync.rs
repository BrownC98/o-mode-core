use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::{
    BatonPolicy, HerdrTarget, LoadedPolicy, LoomTarget, OrcaTarget, PaseoTarget, Role,
    RoleOverride, atomic_write_file, backup_file, expand_home, load_local_config, load_policy,
    normalize_newlines, normalize_program, read_json_file, render_role_frontmatter, timestamp_id,
    validate_role_invariants,
};

const ORCA_JOB_KEYS: &[&str] = &[
    "planner",
    "lead",
    "designer",
    "worker-easy",
    "worker-mid",
    "worker-high",
    "reviewer",
];

const BACKUP_MANIFEST_FILE: &str = "backup-manifest.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    DryRun,
    Apply,
    Check,
}

enum OpAction {
    File {
        path: PathBuf,
        exists: bool,
        after: String,
    },
    LoomSqlite {
        db_path: PathBuf,
        desired_roles: Value,
    },
}

pub struct PlannedOp {
    pub adapter: &'static str,
    pub kind: &'static str,
    pub target: String,
    pub label: String,
    pub changed: bool,
    action: OpAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncItemResult {
    pub adapter: String,
    pub kind: String,
    pub label: String,
    pub target: String,
    pub changed: bool,
    pub applied: bool,
    pub backed_up: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub mode: SyncMode,
    pub config_path: String,
    pub backup_root: Option<String>,
    pub total: usize,
    pub changed_count: usize,
    pub ok: bool,
    pub results: Vec<SyncItemResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifestEntry {
    pub adapter: String,
    pub kind: String,
    pub label: String,
    pub target: String,
    pub backup_rel: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub id: String,
    pub file_count: usize,
    pub has_manifest: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupsList {
    pub backup_dir: String,
    pub items: Vec<BackupSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    pub ok: bool,
    pub backup_id: String,
    pub restored_count: usize,
    pub restored_targets: Vec<String>,
}

fn plan_file_write(
    adapter: &'static str,
    target_path: PathBuf,
    next_content: String,
    label: String,
) -> Result<PlannedOp> {
    let exists = target_path.exists();
    let before = if exists {
        Some(fs::read_to_string(&target_path).with_context(|| {
            format!("failed reading existing target {}", target_path.display())
        })?)
    } else {
        None
    };
    let normalized_next = normalize_newlines(&next_content);
    let changed = match &before {
        Some(b) => normalize_newlines(b) != normalized_next,
        None => true,
    };
    Ok(PlannedOp {
        adapter,
        kind: "file",
        target: target_path.display().to_string(),
        label,
        changed,
        action: OpAction::File {
            path: target_path,
            exists,
            after: normalized_next,
        },
    })
}

fn pretty_json_nl(val: &Value) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string_pretty(val)?))
}

fn plan_herdr(policy: &LoadedPolicy, target: &HerdrTarget) -> Result<Vec<PlannedOp>> {
    if target.enabled == Some(false) {
        return Ok(Vec::new());
    }
    let mut ops = Vec::new();

    if let Some(ref roles_dir_str) = target.roles_dir {
        let roles_dir = expand_home(roles_dir_str);
        for base_role in &policy.roles {
            let mut role = base_role.clone();
            if let Some(ov) = target.role_overrides.get(&base_role.key) {
                apply_role_override(&mut role, ov);
            }
            role.program = normalize_program(&role.program);
            validate_role_invariants(&role.key, &role.program, &role.model, &role.effort)
                .map_err(|e| anyhow::anyhow!("herdr target override policy violation: {e}"))?;
            let file_path = roles_dir.join(format!("{}.md", role.key));
            ops.push(plan_file_write(
                "herdr",
                file_path,
                render_role_frontmatter(&role),
                format!("herdr role {}", role.key),
            )?);
        }
        if let Some(agent_dir) = roles_dir.parent() {
            ops.push(plan_file_write(
                "herdr",
                agent_dir.join("intro.md"),
                policy.intro.clone(),
                "herdr agent/intro.md".into(),
            )?);
        }
    }

    if let Some(ref prog_str) = target.programs_json {
        let prog_path = expand_home(prog_str);
        if prog_path.exists() {
            let mut next: Value = read_json_file(&prog_path)?;
            if let Some(programs) = next.get_mut("programs").and_then(|v| v.as_object_mut()) {
                let grok_info = programs.get("grok").and_then(|g| {
                    let run = g.get("run").and_then(|r| r.as_array()).cloned()?;
                    let icon = g.get("icon").cloned();
                    Some((run, icon))
                });
                if let (Some((grok_run, grok_icon)), Some(cursor_obj)) = (
                    grok_info,
                    programs.get_mut("cursor").and_then(|v| v.as_object_mut()),
                ) {
                    if !cursor_obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty())
                    {
                        cursor_obj.insert("name".into(), json!("Grok Build (cursor)"));
                    }
                    if let Some(icon) = grok_icon
                        && !icon.is_null()
                    {
                        cursor_obj.insert("icon".into(), icon);
                    }
                    cursor_obj.insert("run".into(), Value::Array(grok_run));
                }
            }
            ops.push(plan_file_write(
                "herdr",
                prog_path,
                pretty_json_nl(&next)?,
                "herdr programs.json (cursor→grok)".into(),
            )?);
        }
    }

    Ok(ops)
}

fn apply_role_override(role: &mut Role, ov: &RoleOverride) {
    if let Some(v) = &ov.name {
        role.name = v.clone();
    }
    if let Some(v) = &ov.program {
        role.program = v.clone();
    }
    if let Some(v) = &ov.model {
        role.model = v.clone();
    }
    if let Some(v) = &ov.effort {
        role.effort = v.clone();
    }
    if let Some(v) = &ov.fallback {
        role.fallback = v.clone();
    }
    if let Some(v) = &ov.duty {
        role.duty = v.clone();
    }
}

struct ResolvedPaseoRole {
    provider: String,
    model: String,
    effort: String,
    mode_id: String,
    options: Option<Map<String, Value>>,
}

fn resolve_paseo_role(role: &Role, ov: Option<&RoleOverride>) -> Result<ResolvedPaseoRole> {
    let raw_provider = ov
        .and_then(|o| o.provider.as_deref().or(o.program.as_deref()))
        .unwrap_or(&role.program);
    let provider = normalize_program(raw_provider);
    let model = ov
        .and_then(|o| o.model.as_deref())
        .unwrap_or(&role.model)
        .to_string();
    let effort = ov
        .and_then(|o| o.thinking_option_id.as_deref().or(o.effort.as_deref()))
        .unwrap_or(&role.effort)
        .to_string();
    validate_role_invariants(&role.key, &provider, &model, &effort)
        .map_err(|e| anyhow::anyhow!("paseo target override policy violation: {e}"))?;
    let mode_id = ov
        .and_then(|o| o.mode_id.clone())
        .or_else(|| role.paseo.mode_id.clone())
        .unwrap_or_else(|| match provider.as_str() {
            "grok" => "agent".into(),
            "codex" => "full-access".into(),
            _ => "bypassPermissions".into(),
        });
    let options = ov.and_then(|o| o.options.clone()).or_else(|| {
        role.paseo
            .options
            .as_ref()
            .filter(|m| !m.is_empty())
            .cloned()
    });
    Ok(ResolvedPaseoRole {
        provider,
        model,
        effort,
        mode_id,
        options,
    })
}

fn build_paseo_profiles(
    policy: &LoadedPolicy,
    existing_profiles: &[Value],
    role_overrides: &HashMap<String, RoleOverride>,
) -> Result<Vec<Value>> {
    let by_name: HashMap<&str, &Value> = existing_profiles
        .iter()
        .filter_map(|p| p.get("name").and_then(|v| v.as_str()).map(|n| (n, p)))
        .collect();

    let mut out = Vec::with_capacity(policy.roles.len());
    for role in &policy.roles {
        let existing = by_name.get(role.name.as_str()).copied();
        let ov = role_overrides.get(&role.key);
        let resolved = resolve_paseo_role(role, ov)?;
        let ids = existing
            .and_then(|e| e.get("ids"))
            .cloned()
            .unwrap_or_else(|| {
                json!({
                    "WIN": format!("role-{}", role.key),
                    "WSL": format!("role-{}", role.key),
                })
            });
        let model_wsl = ov.and_then(|o| o.model_wsl.clone()).or_else(|| {
            existing
                .and_then(|e| e.get("modelWSL"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });

        let mut entry = Map::new();
        entry.insert("name".into(), json!(role.name));
        entry.insert("provider".into(), json!(resolved.provider));
        if !resolved.model.is_empty() {
            entry.insert("model".into(), json!(resolved.model));
        }
        if !resolved.mode_id.is_empty() {
            entry.insert("modeId".into(), json!(resolved.mode_id));
        }
        if !resolved.effort.is_empty() {
            entry.insert("thinkingOptionId".into(), json!(resolved.effort));
        }
        if let Some(opts) = resolved.options {
            entry.insert("options".into(), Value::Object(opts));
        }
        entry.insert("ids".into(), ids);
        if let Some(mw) = model_wsl
            && !mw.is_empty()
        {
            entry.insert("modelWSL".into(), json!(mw));
        }
        out.push(Value::Object(entry));
    }
    Ok(out)
}

fn build_host_profiles(
    profiles: &[Value],
    host: &str,
    existing_daemon_profiles: &[Value],
    baton: &BatonPolicy,
) -> Vec<Value> {
    let existing_by_name: HashMap<&str, &Value> = existing_daemon_profiles
        .iter()
        .filter_map(|p| p.get("name").and_then(|v| v.as_str()).map(|n| (n, p)))
        .collect();

    let mut result: Vec<Value> = profiles
        .iter()
        .map(|p| {
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let existing = existing_by_name.get(name).copied();
            let id = existing
                .and_then(|e| e.get("id").and_then(|v| v.as_str()))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    p.get("ids")
                        .and_then(|ids| ids.get(host))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("role-{name}"));
            let model = if host == "WSL" {
                p.get("modelWSL")
                    .or_else(|| p.get("model"))
                    .and_then(|v| v.as_str())
            } else {
                p.get("model").and_then(|v| v.as_str())
            };

            let mut out = Map::new();
            out.insert("id".into(), json!(id));
            if !name.is_empty() {
                out.insert("name".into(), json!(name));
            }
            if let Some(prov) = p.get("provider").and_then(|v| v.as_str())
                && !prov.is_empty()
            {
                out.insert("provider".into(), json!(prov));
            }
            if let Some(m) = model
                && !m.is_empty()
            {
                out.insert("model".into(), json!(m));
            }
            if let Some(mode_id) = p.get("modeId").and_then(|v| v.as_str())
                && !mode_id.is_empty()
            {
                out.insert("modeId".into(), json!(mode_id));
            }
            if let Some(t) = p.get("thinkingOptionId").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                out.insert("thinkingOptionId".into(), json!(t));
            }
            if let Some(opts) = p.get("options")
                && !opts.is_null()
            {
                out.insert("options".into(), opts.clone());
            }
            let notes = existing
                .and_then(|e| e.get("notes"))
                .cloned()
                .unwrap_or_else(|| json!(""));
            out.insert("notes".into(), notes);
            Value::Object(out)
        })
        .collect();

    let target_name = if baton.target_profile.is_empty() {
        "Grok Build"
    } else {
        baton.target_profile.as_str()
    };
    let has_target = result.iter().any(|p| {
        p.get("name").and_then(|v| v.as_str()) == Some(target_name)
            && p.get("provider").and_then(|v| v.as_str()) == Some(baton.target_provider.as_str())
    });
    if !has_target {
        let existing_target = existing_by_name.get(target_name).copied();
        let id = existing_target
            .and_then(|e| e.get("id").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .unwrap_or("profile-grok-build");
        let notes = existing_target
            .and_then(|e| e.get("notes"))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let mut target_obj = Map::new();
        target_obj.insert("id".into(), json!(id));
        target_obj.insert("name".into(), json!(target_name));
        target_obj.insert("provider".into(), json!(baton.target_provider));
        target_obj.insert("model".into(), json!(baton.default_model));
        target_obj.insert("modeId".into(), json!("agent"));
        target_obj.insert("thinkingOptionId".into(), json!(baton.default_effort));
        target_obj.insert("options".into(), json!({ "auto_accept": true }));
        target_obj.insert("notes".into(), notes);
        result.push(Value::Object(target_obj));
    }

    let managed_ids: HashSet<String> = result
        .iter()
        .filter_map(|p| p.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let managed_names: HashSet<String> = result
        .iter()
        .filter_map(|p| p.get("name").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    for existing in existing_daemon_profiles {
        let id_managed = existing
            .get("id")
            .and_then(|v| v.as_str())
            .is_some_and(|id| managed_ids.contains(id));
        let name_managed = existing
            .get("name")
            .and_then(|v| v.as_str())
            .is_some_and(|name| managed_names.contains(name));
        if !id_managed && !name_managed {
            result.push(existing.clone());
        }
    }

    result
}

fn plan_paseo(policy: &LoadedPolicy, target: &PaseoTarget) -> Result<Vec<PlannedOp>> {
    if target.enabled == Some(false) {
        return Ok(Vec::new());
    }
    let mut ops = Vec::new();
    let plugin_dir = target.plugin_dir.as_deref().map(expand_home);

    let mut existing_profiles: Vec<Value> = Vec::new();
    let mut existing_baton = Map::new();
    if let Some(ref pdir) = plugin_dir {
        let profiles_path = pdir.join("docs").join("roles").join("profiles.json");
        if profiles_path.exists() {
            existing_profiles = read_json_file(&profiles_path)?;
        }
        let baton_path = pdir.join("docs").join("roles").join("baton-switch.json");
        if baton_path.exists() {
            existing_baton = read_json_file(&baton_path)?;
        }
    }

    let profiles = build_paseo_profiles(policy, &existing_profiles, &target.role_overrides)?;
    let switch_template = existing_baton
        .get("switchTemplate")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&policy.baton.switch_template)
        .to_string();
    let skip = existing_baton
        .get("skip")
        .cloned()
        .unwrap_or_else(|| json!([]));

    let mut baton_values = Map::new();
    baton_values.insert("table".into(), Value::Array(policy.baton.table.clone()));
    baton_values.insert("targetProvider".into(), json!(policy.baton.target_provider));
    baton_values.insert("targetProfile".into(), json!(policy.baton.target_profile));
    baton_values.insert(
        "legacyDrainProviders".into(),
        json!(policy.baton.legacy_drain_providers),
    );
    baton_values.insert("switchTemplate".into(), json!(switch_template));
    baton_values.insert("skip".into(), skip);
    baton_values.insert("retryMinutes".into(), json!(policy.baton.retry_minutes));
    baton_values.insert("fallbackHours".into(), json!(policy.baton.fallback_hours));
    let baton_val = Value::Object(baton_values);

    if let Some(ref pdir) = plugin_dir {
        let profiles_path = pdir.join("docs").join("roles").join("profiles.json");
        ops.push(plan_file_write(
            "paseo",
            profiles_path,
            pretty_json_nl(&Value::Array(profiles.clone()))?,
            "paseo docs/roles/profiles.json".into(),
        )?);

        let baton_path = pdir.join("docs").join("roles").join("baton-switch.json");
        ops.push(plan_file_write(
            "paseo",
            baton_path,
            pretty_json_nl(&baton_val)?,
            "paseo docs/roles/baton-switch.json".into(),
        )?);

        let roles_dir = pdir.join("agent").join("roles");
        for base_role in &policy.roles {
            let mut role = base_role.clone();
            let resolved = resolve_paseo_role(base_role, target.role_overrides.get(&base_role.key))?;
            role.program = resolved.provider;
            role.model = resolved.model;
            role.effort = resolved.effort;
            ops.push(plan_file_write(
                "paseo",
                roles_dir.join(format!("{}.md", role.key)),
                render_role_frontmatter(&role),
                format!("paseo agent/roles/{}.md", role.key),
            )?);
        }
        ops.push(plan_file_write(
            "paseo",
            pdir.join("agent").join("intro.md"),
            policy.intro.clone(),
            "paseo agent/intro.md".into(),
        )?);
    }

    for cfg in &target.configs {
        let cfg_path = expand_home(&cfg.config_path);
        if !cfg_path.exists() {
            continue;
        }
        let host = if cfg.host == "WIN" { "WIN" } else { "WSL" };
        let mut next: Value = read_json_file(&cfg_path)?;
        let root = next
            .as_object_mut()
            .context("paseo config.json must be a JSON object")?;

        if let Some(ref grok_cmd) = cfg.grok_command {
            if !root.contains_key("agents") {
                root.insert("agents".into(), json!({}));
            }
            let agents = root
                .get_mut("agents")
                .and_then(|v| v.as_object_mut())
                .context("agents must be object")?;
            if !agents.contains_key("providers") {
                agents.insert("providers".into(), json!({}));
            }
            let providers = agents
                .get_mut("providers")
                .and_then(|v| v.as_object_mut())
                .context("agents.providers must be object")?;
            let existing_env = providers
                .get("grok")
                .and_then(|g| g.get("env"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut grok_obj = Map::new();
            grok_obj.insert("extends".into(), json!("acp"));
            grok_obj.insert("label".into(), json!("Grok Build"));
            grok_obj.insert(
                "description".into(),
                json!("Grok Build CLI (ACP: grok agent stdio)"),
            );
            grok_obj.insert("command".into(), json!(grok_cmd));
            grok_obj.insert("env".into(), existing_env);
            providers.insert("grok".into(), Value::Object(grok_obj));
        }

        if !root.contains_key("daemon") {
            root.insert("daemon".into(), json!({}));
        }
        let daemon = root
            .get_mut("daemon")
            .and_then(|v| v.as_object_mut())
            .context("daemon must be object")?;
        let existing_daemon_profiles = daemon
            .get("agentProfiles")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let next_profiles =
            build_host_profiles(&profiles, host, &existing_daemon_profiles, &policy.baton);
        daemon.insert("agentProfiles".into(), Value::Array(next_profiles));

        ops.push(plan_file_write(
            "paseo",
            cfg_path.clone(),
            pretty_json_nl(&next)?,
            format!("paseo {host} config.json"),
        )?);

        if let Some(parent) = cfg_path.parent() {
            let switch_path = parent
                .join("plugin-settings")
                .join("baton")
                .join("switch.json");
            let mut switch_doc = Map::new();
            switch_doc.insert("version".into(), json!(1));
            switch_doc.insert("values".into(), baton_val.clone());
            ops.push(plan_file_write(
                "paseo",
                switch_path,
                pretty_json_nl(&Value::Object(switch_doc))?,
                format!("paseo {host} plugin-settings/baton/switch.json"),
            )?);
        }
    }

    Ok(ops)
}

fn build_loom_roles(policy: &LoadedPolicy, include_designer: bool) -> Value {
    let to_loom = |name: &str, key: &str, default_duty: &str, allow_agent: bool| -> Value {
        let role = policy.role_by_key(key);
        let duty = role
            .map(|r| r.duty.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_duty);
        let agent = role
            .filter(|_| allow_agent)
            .map(|r| r.program.as_str())
            .filter(|s| !s.is_empty());
        let model = role
            .filter(|_| allow_agent)
            .map(|r| r.model.as_str())
            .filter(|s| !s.is_empty());
        let effort = role
            .filter(|_| allow_agent)
            .map(|r| r.effort.as_str())
            .filter(|s| !s.is_empty());
        json!({
            "name": name,
            "duty": duty,
            "agent": agent,
            "model": model,
            "effort": effort,
        })
    };

    let mut list = vec![
        to_loom("총괄", "lead", "범위, 배정, 사용자 승인, 노드 회수", false),
        to_loom(
            "코디",
            "planner",
            "작업 하나의 조사, 설계, 목업, 워커 명세와 결과 검수",
            true,
        ),
    ];
    if include_designer {
        list.push(to_loom(
            "디자이너",
            "designer",
            "화면·사용 흐름 설계, 목업 및 디자인 결정 문서 작성",
            true,
        ));
    }
    list.push(to_loom(
        "워커",
        "worker-mid",
        "정해진 편집 범위의 구현과 검증. 다시 위임하지 않는다",
        true,
    ));
    list.push(to_loom(
        "고위험 워커",
        "worker-high",
        "저장 형식, 인증, 동시성, 데이터 손실 경로, 여러 모듈의 계약을 바꾸는 편집 범위의 구현과 검증. 다시 위임하지 않는다",
        true,
    ));
    list.push(to_loom(
        "검토자",
        "reviewer",
        "병합 전 브랜치 diff에서 결함을 찾고 랩터-3이 잘 적용되었는지 점검한다. 읽기 전용, 보고만 한다",
        true,
    ));
    Value::Array(list)
}

async fn plan_loom(policy: &LoadedPolicy, target: &LoomTarget) -> Result<Vec<PlannedOp>> {
    if target.enabled == Some(false) {
        return Ok(Vec::new());
    }
    let Some(ref db_str) = target.db_path else {
        return Ok(Vec::new());
    };
    let db_path = expand_home(db_str);
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let desired_roles = build_loom_roles(policy, target.include_designer != Some(false));
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM settings WHERE id = 1")
        .fetch_optional(&pool)
        .await?;
    pool.close().await;

    let Some((raw_value,)) = row else {
        return Ok(Vec::new());
    };
    let current_settings: Value = serde_json::from_str(&raw_value)?;
    let changed = current_settings.get("roles") != Some(&desired_roles);

    Ok(vec![PlannedOp {
        adapter: "loom",
        kind: "sqlite",
        target: format!("{}#settings[id=1].roles", db_path.display()),
        label: "loom.db settings.roles".into(),
        changed,
        action: OpAction::LoomSqlite {
            db_path,
            desired_roles,
        },
    }])
}

fn ts_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn render_orca_jobs_ts(
    policy: &LoadedPolicy,
    role_overrides: &HashMap<String, RoleOverride>,
) -> Result<String> {
    let mut lines = vec![
        "// Generated by o-mode-core (omode-sync). Edit policy/roles.json or ~/.o-mode/local.json instead.".to_string(),
        "import { readFileSync } from 'node:fs';".to_string(),
        "import type { AgentJob } from './protocol.ts';".to_string(),
        String::new(),
        "export const jobs: Record<AgentJob, { program: string; model: string; effort: string }> = {".to_string(),
    ];
    for &key in ORCA_JOB_KEYS {
        let Some(base) = policy.role_by_key(key) else {
            continue;
        };
        let ov = role_overrides.get(key);
        let program = normalize_program(
            ov.and_then(|o| o.program.as_deref())
                .unwrap_or(&base.program),
        );
        let model = ov
            .and_then(|o| o.model.as_deref())
            .unwrap_or(&base.model);
        let effort = ov
            .and_then(|o| o.effort.as_deref())
            .unwrap_or(&base.effort);
        validate_role_invariants(key, &program, model, effort)
            .map_err(|e| anyhow::anyhow!("orca target override policy violation: {e}"))?;
        let formatted_key = if key.contains('-') {
            ts_single_quote(key)
        } else {
            key.to_string()
        };
        lines.push(format!(
            "  {formatted_key}: {{ program: {}, model: {}, effort: {} }},",
            ts_single_quote(&program),
            ts_single_quote(model),
            ts_single_quote(effort),
        ));
    }
    lines.push("};".into());
    lines.push(String::new());
    lines.push("export function roleInstructions(job: AgentJob): string {".into());
    lines.push(
        "  return readFileSync(new URL(`../roles/${job}.md`, import.meta.url), 'utf8').trim();"
            .into(),
    );
    lines.push("}".into());
    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn plan_orca(policy: &LoadedPolicy, target: &OrcaTarget) -> Result<Vec<PlannedOp>> {
    if target.enabled == Some(false) {
        return Ok(Vec::new());
    }
    let Some(ref pdir_str) = target.plugin_dir else {
        return Ok(Vec::new());
    };
    let plugin_dir = expand_home(pdir_str);
    let mut ops = Vec::new();
    let dot_re = Regex::new(r"\s*·\s*").expect("valid regex");
    let h1_re = Regex::new(r"^#\s+[^\n]+\n+").expect("valid regex");

    ops.push(plan_file_write(
        "orca",
        plugin_dir.join("src").join("jobs.ts"),
        render_orca_jobs_ts(policy, &target.role_overrides)?,
        "orca src/jobs.ts".into(),
    )?);

    for &key in ORCA_JOB_KEYS {
        let Some(role) = policy.role_by_key(key) else {
            continue;
        };
        let title = dot_re.replace_all(&role.name, " · ");
        let raw_body = normalize_newlines(&role.body);
        let trimmed = raw_body.trim();
        let stripped = h1_re.replace(trimmed, "");
        let body = format!("# {title}\n\n{stripped}\n");
        ops.push(plan_file_write(
            "orca",
            plugin_dir.join("roles").join(format!("{key}.md")),
            body,
            format!("orca roles/{key}.md"),
        )?);
    }

    Ok(ops)
}

pub fn resolve_repo_root(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(env_root) = std::env::var("OMODE_CORE_ROOT")
        && !env_root.trim().is_empty()
    {
        return PathBuf::from(env_root);
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur: Option<&Path> = Some(cwd.as_path());
        while let Some(dir) = cur {
            if dir.join("policy").join("roles.json").exists() {
                return dir.to_path_buf();
            }
            cur = dir.parent();
        }
    }
    PathBuf::from(".")
}

pub async fn run_sync(
    repo_root: &Path,
    config_path: Option<&str>,
    mode: SyncMode,
    only: Option<&HashSet<String>>,
) -> Result<SyncReport> {
    if let Some(set) = only {
        for name in set {
            if !matches!(name.as_str(), "herdr" | "paseo" | "loom" | "orca") {
                bail!(
                    "Unknown --only adapter '{name}' (valid values: herdr, paseo, loom, orca)"
                );
            }
        }
    }
    let (resolved_cfg, local_cfg) = load_local_config(config_path)?;
    let policy = load_policy(repo_root, &local_cfg)?;
    let allow = |name: &str| only.is_none_or(|set| set.contains(name));

    let mut ops = Vec::new();
    if allow("herdr")
        && let Some(ref t) = local_cfg.targets.herdr
    {
        ops.extend(plan_herdr(&policy, t)?);
    }
    if allow("paseo")
        && let Some(ref t) = local_cfg.targets.paseo
    {
        ops.extend(plan_paseo(&policy, t)?);
    }
    if allow("loom")
        && let Some(ref t) = local_cfg.targets.loom
    {
        ops.extend(plan_loom(&policy, t).await?);
    }
    if allow("orca")
        && let Some(ref t) = local_cfg.targets.orca
    {
        ops.extend(plan_orca(&policy, t)?);
    }

    let changed_count = ops.iter().filter(|op| op.changed).count();
    let backup_base = expand_home(
        local_cfg
            .backup_dir
            .as_deref()
            .unwrap_or("~/.o-mode/backups"),
    );
    let backup_root = (mode == SyncMode::Apply && changed_count > 0)
        .then(|| backup_base.join(timestamp_id(Utc::now())));

    let mut manifest: Vec<BackupManifestEntry> = Vec::new();
    let mut results = Vec::with_capacity(ops.len());
    for op in ops {
        let mut backed_up = None;
        let applied = mode == SyncMode::Apply && op.changed;
        if applied {
            match &op.action {
                OpAction::File { path, exists, after } => {
                    if *exists
                        && let Some(ref b_root) = backup_root
                    {
                        let dest = backup_file(path, b_root)?;
                        if let Ok(rel) = dest.strip_prefix(b_root) {
                            manifest.push(BackupManifestEntry {
                                adapter: op.adapter.to_string(),
                                kind: "file".into(),
                                label: op.label.clone(),
                                target: path.display().to_string(),
                                backup_rel: rel.to_string_lossy().replace('\\', "/"),
                            });
                        }
                        backed_up = Some(dest.display().to_string());
                    }
                    atomic_write_file(path, after)?;
                }
                OpAction::LoomSqlite {
                    db_path,
                    desired_roles,
                } => {
                    let opts = SqliteConnectOptions::new()
                        .filename(db_path)
                        .busy_timeout(Duration::from_secs(5));
                    let pool = SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect_with(opts)
                        .await?;
                    if let Some(ref b_root) = backup_root {
                        let raw = db_path.to_string_lossy();
                        let safe_rel = raw.trim_start_matches('/').replace([':', '\\'], "_");
                        let dest = b_root.join(safe_rel);
                        if let Some(parent) = dest.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        if dest.exists() {
                            let _ = fs::remove_file(&dest);
                        }
                        sqlx::query("VACUUM INTO ?")
                            .bind(dest.to_string_lossy().as_ref())
                            .execute(&pool)
                            .await?;
                        backed_up = Some(dest.display().to_string());
                    }
                    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                    let row: Option<(String,)> =
                        sqlx::query_as("SELECT value FROM settings WHERE id = 1")
                            .fetch_optional(&mut *tx)
                            .await?;
                    let Some((raw_value,)) = row else {
                        bail!("loom.db settings[id=1] disappeared before update");
                    };
                    let current_settings: Value = serde_json::from_str(&raw_value)?;
                    if let Some(ref b_root) = backup_root {
                        let snap_path = b_root.join("loom-settings-before.json");
                        atomic_write_file(&snap_path, &pretty_json_nl(&current_settings)?)?;
                        manifest.push(BackupManifestEntry {
                            adapter: "loom".into(),
                            kind: "sqlite".into(),
                            label: op.label.clone(),
                            target: db_path.display().to_string(),
                            backup_rel: "loom-settings-before.json".into(),
                        });
                    }
                    let mut next_settings = current_settings;
                    if let Some(obj) = next_settings.as_object_mut() {
                        obj.insert("roles".into(), desired_roles.clone());
                    }
                    sqlx::query("UPDATE settings SET value = ? WHERE id = 1")
                        .bind(serde_json::to_string(&next_settings)?)
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    pool.close().await;
                }
            }
        }
        results.push(SyncItemResult {
            adapter: op.adapter.to_string(),
            kind: op.kind.to_string(),
            label: op.label,
            target: op.target,
            changed: op.changed,
            applied,
            backed_up,
        });
    }

    if let Some(ref b_root) = backup_root
        && !manifest.is_empty()
    {
        let manifest_path = b_root.join(BACKUP_MANIFEST_FILE);
        atomic_write_file(
            &manifest_path,
            &pretty_json_nl(&serde_json::to_value(&manifest)?)?,
        )?;
    }

    Ok(SyncReport {
        mode,
        config_path: resolved_cfg.display().to_string(),
        backup_root: backup_root.map(|p| p.display().to_string()),
        total: results.len(),
        changed_count,
        ok: if mode == SyncMode::Check {
            changed_count == 0
        } else {
            true
        },
        results,
    })
}

fn count_files_recursive(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            n += count_files_recursive(&p);
        } else if entry.file_name() != BACKUP_MANIFEST_FILE {
            n += 1;
        }
    }
    n
}

fn is_valid_backup_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= 80
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn list_backups(config_path: Option<&str>) -> Result<BackupsList> {
    let (_, local_cfg) = load_local_config(config_path)?;
    let backup_base = expand_home(
        local_cfg
            .backup_dir
            .as_deref()
            .unwrap_or("~/.o-mode/backups"),
    );
    let mut items = Vec::new();
    if backup_base.exists() {
        for entry in fs::read_dir(&backup_base)?.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if !is_valid_backup_id(&id) {
                continue;
            }
            let has_manifest = path.join(BACKUP_MANIFEST_FILE).exists();
            let file_count = count_files_recursive(&path);
            items.push(BackupSummary {
                id,
                file_count,
                has_manifest,
            });
        }
    }
    items.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(BackupsList {
        backup_dir: backup_base.display().to_string(),
        items,
    })
}

fn collect_allowed_targets(local_cfg: &crate::LocalConfig) -> HashSet<PathBuf> {
    let mut allowed = HashSet::new();
    if let Some(ref h) = local_cfg.targets.herdr {
        if let Some(ref rd) = h.roles_dir {
            let base = expand_home(rd);
            for k in [
                "lead",
                "planner",
                "designer",
                "worker-easy",
                "worker-mid",
                "worker-high",
                "reviewer",
                "inquiry-resolver",
            ] {
                allowed.insert(base.join(format!("{k}.md")));
            }
            if let Some(parent) = base.parent() {
                allowed.insert(parent.join("intro.md"));
            }
        }
        if let Some(ref pj) = h.programs_json {
            allowed.insert(expand_home(pj));
        }
    }
    if let Some(ref p) = local_cfg.targets.paseo {
        if let Some(ref pd) = p.plugin_dir {
            let base = expand_home(pd);
            allowed.insert(base.join("docs").join("roles").join("profiles.json"));
            allowed.insert(base.join("docs").join("roles").join("baton-switch.json"));
            allowed.insert(base.join("agent").join("intro.md"));
            for k in [
                "lead",
                "planner",
                "designer",
                "worker-easy",
                "worker-mid",
                "worker-high",
                "reviewer",
                "inquiry-resolver",
            ] {
                allowed.insert(base.join("agent").join("roles").join(format!("{k}.md")));
            }
        }
        for cfg in &p.configs {
            let cp = expand_home(&cfg.config_path);
            if let Some(parent) = cp.parent() {
                allowed.insert(
                    parent
                        .join("plugin-settings")
                        .join("baton")
                        .join("switch.json"),
                );
            }
            allowed.insert(cp);
        }
    }
    if let Some(ref l) = local_cfg.targets.loom
        && let Some(ref db) = l.db_path
    {
        allowed.insert(expand_home(db));
    }
    if let Some(ref o) = local_cfg.targets.orca
        && let Some(ref pd) = o.plugin_dir
    {
        let base = expand_home(pd);
        allowed.insert(base.join("src").join("jobs.ts"));
        for k in ORCA_JOB_KEYS {
            allowed.insert(base.join("roles").join(format!("{k}.md")));
        }
    }
    allowed
}

fn collect_backup_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_backup_files(root, &p, out);
        } else if entry.file_name() != BACKUP_MANIFEST_FILE
            && let Ok(rel) = p.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
}

pub async fn restore_backup(config_path: Option<&str>, backup_id: &str) -> Result<RestoreReport> {
    if !is_valid_backup_id(backup_id) {
        bail!("Invalid backup id: {backup_id}");
    }
    let (_, local_cfg) = load_local_config(config_path)?;
    let backup_base = expand_home(
        local_cfg
            .backup_dir
            .as_deref()
            .unwrap_or("~/.o-mode/backups"),
    );
    let backup_root = backup_base.join(backup_id);
    if !backup_root.is_dir() {
        bail!("Backup not found: {backup_id}");
    }

    let allowed = collect_allowed_targets(&local_cfg);
    let mut restored_targets = Vec::new();
    let manifest_path = backup_root.join(BACKUP_MANIFEST_FILE);

    if manifest_path.exists() {
        let entries: Vec<BackupManifestEntry> = read_json_file(&manifest_path)?;
        for entry in entries {
            let target_path = PathBuf::from(&entry.target);
            if !allowed.contains(&target_path) {
                continue;
            }
            if entry.backup_rel.contains("..") || entry.backup_rel.starts_with('/') {
                continue;
            }
            let src = backup_root.join(&entry.backup_rel);
            if !src.is_file() {
                continue;
            }
            if entry.kind == "sqlite" {
                let raw = fs::read_to_string(&src)?;
                let _: Value = serde_json::from_str(&raw)?;
                let opts = SqliteConnectOptions::new()
                    .filename(&target_path)
                    .busy_timeout(Duration::from_secs(5));
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_with(opts)
                    .await?;
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                sqlx::query("UPDATE settings SET value = ? WHERE id = 1")
                    .bind(&raw)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                pool.close().await;
                restored_targets.push(entry.target);
            } else {
                let content = fs::read_to_string(&src)?;
                atomic_write_file(&target_path, &content)?;
                restored_targets.push(entry.target);
            }
        }
    } else {
        let mut rels = Vec::new();
        collect_backup_files(&backup_root, &backup_root, &mut rels);
        for rel in rels {
            if rel.to_string_lossy() == "loom-settings-before.json" {
                if let Some(ref l) = local_cfg.targets.loom
                    && let Some(ref db_str) = l.db_path
                {
                    let db_path = expand_home(db_str);
                    if db_path.exists() {
                        let raw = fs::read_to_string(backup_root.join(&rel))?;
                        let _: Value = serde_json::from_str(&raw)?;
                        let opts = SqliteConnectOptions::new()
                            .filename(&db_path)
                            .busy_timeout(Duration::from_secs(5));
                        let pool = SqlitePoolOptions::new()
                            .max_connections(1)
                            .connect_with(opts)
                            .await?;
                        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                        sqlx::query("UPDATE settings SET value = ? WHERE id = 1")
                            .bind(&raw)
                            .execute(&mut *tx)
                            .await?;
                        tx.commit().await?;
                        pool.close().await;
                        restored_targets.push(db_path.display().to_string());
                    }
                }
                continue;
            }
            let target_path = PathBuf::from("/").join(&rel);
            if !allowed.contains(&target_path) {
                continue;
            }
            let src = backup_root.join(&rel);
            let content = fs::read_to_string(&src)?;
            atomic_write_file(&target_path, &content)?;
            restored_targets.push(target_path.display().to_string());
        }
    }

    Ok(RestoreReport {
        ok: true,
        backup_id: backup_id.to_string(),
        restored_count: restored_targets.len(),
        restored_targets,
    })
}
