use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CommonError;

pub const GROK_DESIGNER_MODEL: &str = "claude-opus-5-5";
pub const GROK_DESIGNER_EFFORT: &str = "medium";
pub const GROK_DEFAULT_MODEL: &str = "gemini-4-neon";
pub const GROK_DEFAULT_EFFORT: &str = "high";
pub const INTRO_REQUIRED_PLACEHOLDERS: &[&str] = &[
    "{{role}}",
    "{{up}}",
    "{{skill_path}}",
    "{{omode_cmd}}",
    "{{hc_cmd}}",
    "{{wsl_note}}",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaseoRoleMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Role {
    pub key: String,
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub fallback: String,
    #[serde(default)]
    pub duty: String,
    #[serde(default)]
    pub paseo: PaseoRoleMeta,
    #[serde(skip)]
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleOverride {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, rename = "modelWSL")]
    pub model_wsl: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub thinking_option_id: Option<String>,
    #[serde(default)]
    pub fallback: Option<String>,
    #[serde(default)]
    pub duty: Option<String>,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub options: Option<Map<String, Value>>,
    #[serde(default)]
    pub paseo: Option<PaseoRoleMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RolesDoc {
    pub schema_version: u32,
    pub roles: Vec<Role>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatonPolicy {
    pub schema_version: u32,
    #[serde(default)]
    pub cursor_redirect: String,
    pub target_provider: String,
    pub target_profile: String,
    #[serde(default)]
    pub legacy_drain_providers: Vec<String>,
    pub default_model: String,
    pub default_effort: String,
    #[serde(default)]
    pub default_fallback: String,
    pub retry_minutes: u64,
    pub fallback_hours: u64,
    #[serde(default)]
    pub table: Vec<Value>,
    #[serde(default)]
    pub switch_template: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgramsPolicy {
    pub schema_version: u32,
    #[serde(default)]
    pub aliases: Map<String, Value>,
    #[serde(default)]
    pub programs: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalConfig {
    #[serde(default)]
    pub backup_dir: Option<String>,
    #[serde(default)]
    pub role_files_dir: Option<String>,
    #[serde(default)]
    pub role_overrides: HashMap<String, RoleOverride>,
    #[serde(default)]
    pub targets: TargetsConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetsConfig {
    #[serde(default)]
    pub herdr: Option<HerdrTarget>,
    #[serde(default)]
    pub paseo: Option<PaseoTarget>,
    #[serde(default)]
    pub loom: Option<LoomTarget>,
    #[serde(default)]
    pub orca: Option<OrcaTarget>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HerdrTarget {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub roles_dir: Option<String>,
    #[serde(default)]
    pub programs_json: Option<String>,
    #[serde(default)]
    pub state_dir: Option<String>,
    #[serde(default)]
    pub role_overrides: HashMap<String, RoleOverride>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaseoHostConfig {
    pub host: String,
    pub config_path: String,
    #[serde(default)]
    pub grok_command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaseoTarget {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub plugin_dir: Option<String>,
    #[serde(default)]
    pub configs: Vec<PaseoHostConfig>,
    #[serde(default)]
    pub role_overrides: HashMap<String, RoleOverride>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoomTarget {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub db_path: Option<String>,
    #[serde(default)]
    pub include_designer: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaTarget {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub plugin_dir: Option<String>,
    #[serde(default)]
    pub role_overrides: HashMap<String, RoleOverride>,
}

#[derive(Debug, Clone)]
pub struct LoadedPolicy {
    pub roles: Vec<Role>,
    pub baton: BatonPolicy,
    pub programs: ProgramsPolicy,
    pub intro: String,
}

impl LoadedPolicy {
    pub fn role_by_key(&self, key: &str) -> Option<&Role> {
        self.roles.iter().find(|r| r.key == key)
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_home(input: &str) -> PathBuf {
    if input == "~" {
        return home_dir();
    }
    if let Some(rest) = input.strip_prefix("~/").or_else(|| input.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    PathBuf::from(input)
}

pub fn normalize_program(program: &str) -> String {
    let lower = program.trim().to_ascii_lowercase();
    if lower == "cursor" {
        "grok".to_string()
    } else {
        lower
    }
}

pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, CommonError> {
    let raw = fs::read_to_string(path).map_err(|source| CommonError::Io {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_str(&raw).map_err(|source| CommonError::Json {
        path: path.display().to_string(),
        source,
    })
}

pub fn load_local_config(config_path: Option<&str>) -> Result<(PathBuf, LocalConfig), CommonError> {
    let resolved = match config_path {
        Some(p) => expand_home(p),
        None => home_dir().join(".o-mode").join("local.json"),
    };
    if !resolved.exists() {
        return Err(CommonError::LocalConfigMissing(resolved.display().to_string()));
    }
    let cfg: LocalConfig = read_json_file(&resolved)?;
    Ok((resolved, cfg))
}

pub fn validate_role_invariants(
    role_key: &str,
    program: &str,
    model: &str,
    effort: &str,
) -> Result<(), String> {
    if program == "cursor" {
        return Err(format!(
            "role {role_key}: program \"cursor\" is forbidden (must be \"grok\")"
        ));
    }
    if program == "claude" {
        return Err(format!(
            "role {role_key}: program \"claude\" is forbidden for default roles (use --force-program on explicit human order)"
        ));
    }
    if program == "grok" {
        if role_key == "designer" {
            if model != GROK_DESIGNER_MODEL || effort != GROK_DESIGNER_EFFORT {
                return Err(format!(
                    "role designer: Grok designer must be {GROK_DESIGNER_MODEL}/{GROK_DESIGNER_EFFORT}, got {model}/{effort}"
                ));
            }
        } else if model != GROK_DEFAULT_MODEL || effort != GROK_DEFAULT_EFFORT {
            return Err(format!(
                "role {role_key}: non-designer Grok role must be {GROK_DEFAULT_MODEL}/{GROK_DEFAULT_EFFORT}, got {model}/{effort}"
            ));
        }
    }
    Ok(())
}

pub fn validate_policy(policy: &LoadedPolicy) -> Result<(), CommonError> {
    static KEY_RE: OnceLock<Regex> = OnceLock::new();
    let key_re = KEY_RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9-]{0,31}$").expect("valid regex"));
    let mut errors = Vec::new();

    if policy.roles.is_empty() {
        errors.push("policy.roles must be a non-empty array".to_string());
    }

    let mut seen = HashSet::new();
    for role in &policy.roles {
        if !key_re.is_match(&role.key) {
            errors.push(format!("invalid role key: {}", role.key));
        }
        if !seen.insert(role.key.clone()) {
            errors.push(format!("duplicate role key: {}", role.key));
        }
        if let Err(msg) = validate_role_invariants(&role.key, &role.program, &role.model, &role.effort) {
            errors.push(msg);
        }
    }

    if policy.baton.target_provider == "cursor" {
        errors.push("baton.targetProvider must not be cursor".to_string());
    } else if policy.baton.target_provider != "grok" {
        errors.push(format!("baton.targetProvider must be grok, got {}", policy.baton.target_provider));
    }
    if policy.baton.default_model != GROK_DEFAULT_MODEL || policy.baton.default_effort != GROK_DEFAULT_EFFORT {
        errors.push(format!(
            "baton default Grok model/effort must be {GROK_DEFAULT_MODEL}/{GROK_DEFAULT_EFFORT}"
        ));
    }

    if let Err(msg) = validate_intro_template(&policy.intro) {
        errors.push(msg);
    }

    if !errors.is_empty() {
        return Err(CommonError::PolicyViolation(errors.join("\n- ")));
    }
    Ok(())
}

pub fn validate_intro_template(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("policy/intro.md must not be empty".to_string());
    }
    let missing: Vec<&str> = INTRO_REQUIRED_PLACEHOLDERS
        .iter()
        .copied()
        .filter(|ph| !content.contains(ph))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "policy/intro.md missing required placeholder(s): {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

pub fn read_intro_template(policy_dir: &Path) -> Result<String, CommonError> {
    let intro_path = policy_dir.join("intro.md");
    let raw = fs::read_to_string(&intro_path).map_err(|source| CommonError::Io {
        path: intro_path.display().to_string(),
        source,
    })?;
    let clean = normalize_newlines(&raw);
    Ok(format!("{}\n", clean.trim()))
}

pub fn load_policy(repo_root: &Path, local: &LocalConfig) -> Result<LoadedPolicy, CommonError> {
    load_policy_from_dirs(&repo_root.join("policy"), &repo_root.join("roles"), local)
}

pub fn load_policy_from_dirs(
    policy_dir: &Path,
    roles_dir: &Path,
    local: &LocalConfig,
) -> Result<LoadedPolicy, CommonError> {
    let roles_doc: RolesDoc = read_json_file(&policy_dir.join("roles.json"))?;
    let mut baton: BatonPolicy = read_json_file(&policy_dir.join("baton.json"))?;
    let programs: ProgramsPolicy = read_json_file(&policy_dir.join("programs.json"))?;
    let intro = read_intro_template(policy_dir)?;

    let role_files_dir = local.role_files_dir.as_deref().map(expand_home);
    let mut roles = Vec::with_capacity(roles_doc.roles.len());

    for mut role in roles_doc.roles {
        if let Some(ov) = local.role_overrides.get(&role.key) {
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
            if let Some(p) = &ov.paseo {
                if p.mode_id.is_some() {
                    role.paseo.mode_id = p.mode_id.clone();
                }
                if p.options.is_some() {
                    role.paseo.options = p.options.clone();
                }
            }
        }
        role.program = normalize_program(&role.program);

        let local_body = role_files_dir.as_ref().map(|d| d.join(format!("{}.md", role.key)));
        let default_body = roles_dir.join(format!("{}.md", role.key));
        let body_path = local_body.filter(|p| p.exists()).unwrap_or(default_body);
        role.body = if body_path.exists() {
            let raw = fs::read_to_string(&body_path).map_err(|source| CommonError::Io {
                path: body_path.display().to_string(),
                source,
            })?;
            normalize_newlines(&raw).trim().to_string()
        } else {
            String::new()
        };
        roles.push(role);
    }

    baton.target_provider = normalize_program(&baton.target_provider);
    let policy = LoadedPolicy { roles, baton, programs, intro };
    validate_policy(&policy)?;
    Ok(policy)
}

pub fn render_role_frontmatter(role: &Role) -> String {
    let fields = [
        ("name", role.name.as_str()),
        ("program", role.program.as_str()),
        ("model", role.model.as_str()),
        ("effort", role.effort.as_str()),
        ("fallback", role.fallback.as_str()),
    ];
    let header = fields
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = normalize_newlines(&role.body).trim().to_string();
    format!("---\n{header}\n---\n{body}\n")
}

pub fn backup_file(source: &Path, backup_root: &Path) -> Result<PathBuf, CommonError> {
    let raw = source.to_string_lossy();
    let trimmed = raw.trim_start_matches('/');
    let safe_rel = trimmed.replace([':', '\\'], "_");
    let dest = backup_root.join(safe_rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|source| CommonError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    fs::copy(source, &dest).map_err(|source| CommonError::Io {
        path: dest.display().to_string(),
        source,
    })?;
    Ok(dest)
}

pub fn atomic_write_file(target: &Path, content: &str) -> Result<(), CommonError> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let dest = match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
        }
        _ => target.to_path_buf(),
    };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|source| CommonError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = PathBuf::from(format!(
        "{}.tmp.{}.{}",
        dest.display(),
        std::process::id(),
        seq
    ));
    fs::write(&tmp, content).map_err(|source| CommonError::Io {
        path: tmp.display().to_string(),
        source,
    })?;
    if fs::rename(&tmp, &dest).is_err() {
        let copy_res = fs::copy(&tmp, &dest);
        let _ = fs::remove_file(&tmp);
        copy_res.map_err(|source| CommonError::Io {
            path: dest.display().to_string(),
            source,
        })?;
    }
    Ok(())
}

pub fn timestamp_id(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%dT%H-%M-%S-%3fZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
    }

    #[test]
    fn normalize_program_maps_cursor_to_grok() {
        assert_eq!(normalize_program("cursor"), "grok");
        assert_eq!(normalize_program("CURSOR"), "grok");
        assert_eq!(normalize_program("grok"), "grok");
        assert_eq!(normalize_program("codex"), "codex");
    }

    #[test]
    fn load_policy_enforces_grok_model_invariants() {
        let policy = load_policy(&repo_root(), &LocalConfig::default()).expect("policy loads");
        assert_eq!(policy.roles.len(), 8);

        let designer = policy.role_by_key("designer").expect("designer role");
        assert_eq!(designer.program, "grok");
        assert_eq!(designer.model, GROK_DESIGNER_MODEL);
        assert_eq!(designer.effort, GROK_DESIGNER_EFFORT);

        for role in &policy.roles {
            assert_ne!(role.program, "cursor");
            if role.program == "grok" && role.key != "designer" {
                assert_eq!(role.model, GROK_DEFAULT_MODEL);
                assert_eq!(role.effort, GROK_DEFAULT_EFFORT);
            }
        }
        assert_eq!(policy.baton.target_provider, "grok");
        assert_eq!(policy.baton.legacy_drain_providers, vec!["cursor"]);
    }

    #[test]
    fn validate_policy_rejects_violations() {
        let valid = load_policy(&repo_root(), &LocalConfig::default()).expect("valid");

        let mut bad_cursor = valid.clone();
        bad_cursor.roles[0].program = "cursor".into();
        assert!(validate_policy(&bad_cursor).unwrap_err().to_string().contains("forbidden"));

        let mut bad_planner = valid.clone();
        bad_planner
            .roles
            .iter_mut()
            .find(|r| r.key == "planner")
            .unwrap()
            .model = GROK_DESIGNER_MODEL.into();
        assert!(validate_policy(&bad_planner)
            .unwrap_err()
            .to_string()
            .contains("non-designer Grok role"));

        let mut bad_designer = valid.clone();
        bad_designer
            .roles
            .iter_mut()
            .find(|r| r.key == "designer")
            .unwrap()
            .effort = "high".into();
        assert!(validate_policy(&bad_designer)
            .unwrap_err()
            .to_string()
            .contains("Grok designer must be"));

        let mut bad_intro = valid.clone();
        bad_intro.intro = "missing placeholders".into();
        assert!(validate_policy(&bad_intro)
            .unwrap_err()
            .to_string()
            .contains("missing required placeholder"));

        assert!(validate_intro_template("   \n").unwrap_err().contains("must not be empty"));
    }

    #[test]
    fn load_policy_loads_canonical_intro_template() {
        let policy = load_policy(&repo_root(), &LocalConfig::default()).expect("policy loads");
        for ph in INTRO_REQUIRED_PLACEHOLDERS {
            assert!(policy.intro.contains(ph), "missing placeholder {ph}");
        }
        assert!(policy.intro.contains("STE-Orwell"));
        assert!(policy.intro.contains("Questions tab"));
        assert!(policy.intro.contains("Raptor-3:"));
    }

    #[test]
    fn load_policy_redirects_cursor_override_to_grok() {
        let mut local = LocalConfig::default();
        local.role_overrides.insert(
            "planner".into(),
            RoleOverride {
                program: Some("cursor".into()),
                model: Some(GROK_DEFAULT_MODEL.into()),
                effort: Some(GROK_DEFAULT_EFFORT.into()),
                ..Default::default()
            },
        );
        let policy = load_policy(&repo_root(), &local).expect("loads with redirect");
        assert_eq!(policy.role_by_key("planner").unwrap().program, "grok");
    }
}
