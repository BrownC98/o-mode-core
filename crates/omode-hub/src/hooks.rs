use std::sync::OnceLock;

use omode_common::HookIngestRequest;
use regex::Regex;
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct HookSummary {
    pub tool: Option<String>,
    pub action: String,
    pub error: Option<String>,
    pub notification_is_idle: bool,
}

pub fn normalize_hook_event(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let compact: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match compact.as_str() {
        "pretooluse" => Some("PreToolUse"),
        "posttooluse" => Some("PostToolUse"),
        "posttoolusefailure" => Some("PostToolUseFailure"),
        "stop" => Some("Stop"),
        "stopfailure" => Some("StopFailure"),
        "stopcancelled" | "stopcanceled" => Some("StopCancelled"),
        "notification" => Some("Notification"),
        "sessionstart" => Some("SessionStart"),
        "sessionend" => Some("SessionEnd"),
        "userpromptsubmit" => Some("UserPromptSubmit"),
        _ => None,
    }
}

pub fn telemetry_source_rank(source: Option<&str>) -> u8 {
    match source
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "hook" => 3,
        "push" => 2,
        "passive" => 1,
        _ => 0,
    }
}

pub fn normalize_progress_source(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Some("push"),
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "hook" => Some("hook"),
            "push" => Some("push"),
            "passive" => Some("passive"),
            _ => None,
        },
    }
}

struct RedactRules {
    private_key: Regex,
    auth_header: Regex,
    url_creds: Regex,
    api_key: Regex,
    jwt: Regex,
    kv_secret: Regex,
    cli_flag: Regex,
    whitespace: Regex,
}

fn redact_rules() -> &'static RedactRules {
    static RULES: OnceLock<RedactRules> = OnceLock::new();
    RULES.get_or_init(|| RedactRules {
        private_key: Regex::new(concat!(
            r"-----BEG",
            r"IN [A-Z0-9 ]*PRIVATE KEY-----.*?-----EN",
            r"D [A-Z0-9 ]*PRIVATE KEY-----"
        ))
        .unwrap(),
        auth_header: Regex::new(r"(?i)\b(Bearer|Basic|Token)\s+[A-Za-z0-9._~+/=-]{8,}").unwrap(),
        url_creds: Regex::new(r"(?i)(https?://)([^:@/\s]+):([^@/\s]+)@").unwrap(),
        api_key: Regex::new(
            r"\b(?:sk|xai|ghp|gho|ghu|ghs|ghr|glpat|npm|AIza|AKIA|ASIA|xox[baprs])[-_A-Za-z0-9]{8,}\b",
        )
        .unwrap(),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*)?\b")
            .unwrap(),
        kv_secret: Regex::new(
            r#"(?i)(\b[A-Za-z0-9_]*(?:TOKEN|SECRET|API_?KEY|PASS(?:WORD|WD)?|AUTH_?KEY|PRIVATE_?KEY|ACCESS_?KEY|CREDENTIAL)[A-Za-z0-9_]*\s*[=:]\s*)(?:"[^"]*"|'[^']*'|[^\s&;,|]+)"#,
        )
        .unwrap(),
        cli_flag: Regex::new(
            r#"(?i)(--(?:token|password|passwd|secret|api-?key|auth-?token)(?:=|\s+))(?:"[^"]*"|'[^']*'|[^\s&;|]+)"#,
        )
        .unwrap(),
        whitespace: Regex::new(r"\s+").unwrap(),
    })
}

pub fn redact_hook_text(raw: &str) -> String {
    let rules = redact_rules();
    let flat = raw.replace(['\r', '\n', '\t'], " ");
    let s = rules.private_key.replace_all(&flat, "[REDACTED]");
    let s = rules.auth_header.replace_all(&s, "$1 [REDACTED]");
    let s = rules.url_creds.replace_all(&s, "$1[REDACTED]@");
    let s = rules.api_key.replace_all(&s, "[REDACTED]");
    let s = rules.jwt.replace_all(&s, "[REDACTED]");
    let s = rules.kv_secret.replace_all(&s, "$1[REDACTED]");
    let s = rules.cli_flag.replace_all(&s, "$1[REDACTED]");
    rules.whitespace.replace_all(&s, " ").trim().to_string()
}

pub fn clip_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1).max(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

pub fn short_path(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    let last = parts[parts.len() - 1];
    let lower = last.to_ascii_lowercase();
    let is_generic_entry = parts.len() >= 2
        && lower
            .split_once('.')
            .is_some_and(|(stem, _)| {
                matches!(
                    stem,
                    "index"
                        | "main"
                        | "mod"
                        | "lib"
                        | "page"
                        | "layout"
                        | "route"
                        | "server"
                        | "client"
                )
            });
    if is_generic_entry {
        format!("{}/{last}", parts[parts.len() - 2])
    } else {
        last.to_string()
    }
}

fn spinner_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:thinking|waiting(?:\s+for\s+response|\s+on\s+task\s+output|\s+for\s+[\w\s]+)?|responding|working|processing|generating|reasoning|streaming|loading|connecting|queued|idle|done|ready)(?:\.{2,3}|…)?(?:\s*\(\d+[smh\s\d]*\))?$",
        )
        .unwrap()
    })
}

fn strip_spinner_decorations(raw: &str) -> String {
    static TRAIL_TIMER: OnceLock<Regex> = OnceLock::new();
    let timer_re = TRAIL_TIMER.get_or_init(|| Regex::new(r"\s*\(\d+[smh](?:\s*\d+[smh])*\)\s*$").unwrap());
    let cleaned = raw
        .trim_start_matches(|c: char| {
            c.is_whitespace()
                || ('\u{2800}'..='\u{28FF}').contains(&c)
                || matches!(c, '⏳' | '✳' | '✋' | '●' | '○' | '◐' | '◑' | '◒' | '◓' | '·' | '•' | '-')
        });
    let no_timer = timer_re.replace(cleaned, "");
    no_timer.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn is_spinner_noise(raw: &str) -> bool {
    let cleaned = strip_spinner_decorations(raw);
    if cleaned.is_empty() {
        return true;
    }
    if spinner_re().is_match(&cleaned) {
        return true;
    }
    for sep in [" - ", " — "] {
        if let Some((head, _)) = cleaned.split_once(sep)
            && spinner_re().is_match(head.trim())
        {
            return true;
        }
    }
    false
}

fn value_as_text(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("type"))
            .or_else(|| map.get("error"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| Some(Value::Object(map.clone()).to_string())),
        other => Some(other.to_string()),
    }
}

fn input_str<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> &'a str {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s.trim();
        }
    }
    ""
}

pub fn extract_hook_summary(event: &str, req: &HookIngestRequest) -> HookSummary {
    let tool = req
        .tool_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip_text(&redact_hook_text(s), 48));
    let tool_key = tool.as_deref().unwrap_or("").to_ascii_lowercase();
    let input_obj = req.tool_input.as_ref().and_then(Value::as_object);
    let file_target = input_obj
        .map(|o| input_str(o, &["file_path", "path", "target_file", "target_notebook"]))
        .unwrap_or("");

    let err_raw = value_as_text(req.error.as_ref());
    let detail_raw = req
        .error_details
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let extracted_error = match event {
        "PostToolUseFailure" => {
            let combined = match (&err_raw, &detail_raw) {
                (Some(e), Some(d)) if !e.eq_ignore_ascii_case(d) => format!("{e}: {d}"),
                (Some(e), _) => e.clone(),
                (None, Some(d)) => d.clone(),
                (None, None) => "tool_error".to_string(),
            };
            Some(clip_text(&redact_hook_text(&combined), 96))
        }
        "StopFailure" => {
            let combined = match (&err_raw, &detail_raw) {
                (Some(e), Some(d)) if !e.eq_ignore_ascii_case(d) => format!("{e}: {d}"),
                (Some(e), _) => e.clone(),
                (None, Some(d)) => d.clone(),
                (None, None) => "agent_error".to_string(),
            };
            Some(clip_text(&redact_hook_text(&combined), 100))
        }
        _ => err_raw.map(|e| clip_text(&redact_hook_text(&e), 96)),
    };

    let notification_is_idle = event == "Notification"
        && req
            .notification_type
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains("idle"));

    if let Some(explicit_action) = req
        .action
        .as_deref()
        .map(redact_hook_text)
        .filter(|s| !s.is_empty())
    {
        return HookSummary {
            tool,
            action: clip_text(&explicit_action, 120),
            error: extracted_error,
            notification_is_idle,
        };
    }

    let action = match event {
        "PreToolUse" | "PostToolUse" => {
            if matches!(tool_key.as_str(), "read_file" | "read" | "hashline_read") {
                let target = short_path(file_target);
                if target.is_empty() {
                    "Read file".to_string()
                } else {
                    format!("Read {target}")
                }
            } else if matches!(
                tool_key.as_str(),
                "search_replace"
                    | "hashline_edit"
                    | "edit"
                    | "strreplace"
                    | "multiedit"
                    | "editnotebook"
            ) {
                let target = short_path(file_target);
                if target.is_empty() {
                    "Edit file".to_string()
                } else {
                    format!("Edit {target}")
                }
            } else if matches!(tool_key.as_str(), "write" | "write_file" | "create_file") {
                let target = short_path(file_target);
                if target.is_empty() {
                    "Write file".to_string()
                } else {
                    format!("Write {target}")
                }
            } else if matches!(tool_key.as_str(), "grep" | "ripgrep" | "search") {
                let pat = input_obj
                    .map(|o| input_str(o, &["pattern", "query"]))
                    .unwrap_or("");
                let clean = clip_text(&redact_hook_text(pat), 45);
                if clean.is_empty() {
                    "Grep".to_string()
                } else {
                    format!("Grep {clean}")
                }
            } else if matches!(tool_key.as_str(), "list_dir" | "glob" | "list" | "ls") {
                let glob = input_obj
                    .map(|o| input_str(o, &["glob_pattern", "path"]))
                    .unwrap_or(".");
                let clean = clip_text(&redact_hook_text(glob), 45);
                format!("Glob {}", if clean.is_empty() { "." } else { &clean })
            } else if matches!(tool_key.as_str(), "run_terminal_command" | "shell" | "bash") {
                let cmd = input_obj
                    .map(|o| input_str(o, &["command", "cmd"]))
                    .unwrap_or("");
                let clean = clip_text(&redact_hook_text(cmd), 64);
                if clean.is_empty() {
                    "Run shell".to_string()
                } else {
                    format!("Run {clean}")
                }
            } else if matches!(tool_key.as_str(), "web_search" | "websearch" | "xsearch") {
                let q = input_obj
                    .map(|o| input_str(o, &["query", "search_term"]))
                    .unwrap_or("");
                let clean = clip_text(&redact_hook_text(q), 50);
                if clean.is_empty() {
                    "Web search".to_string()
                } else {
                    format!("Search {clean}")
                }
            } else if matches!(tool_key.as_str(), "web_fetch" | "webfetch" | "fetch") {
                let u = input_obj.map(|o| input_str(o, &["url"])).unwrap_or("");
                let clean = clip_text(&redact_hook_text(u), 50);
                if clean.is_empty() {
                    "Web fetch".to_string()
                } else {
                    format!("Fetch {clean}")
                }
            } else if matches!(tool_key.as_str(), "spawn_subagent" | "task") {
                let desc = input_obj
                    .map(|o| input_str(o, &["description", "subagent_type"]))
                    .unwrap_or("");
                let clean = clip_text(&redact_hook_text(desc), 50);
                if clean.is_empty() {
                    "Subagent".to_string()
                } else {
                    format!("Subagent {clean}")
                }
            } else {
                let hint = if !file_target.is_empty() {
                    short_path(file_target)
                } else {
                    let raw_hint = input_obj
                        .map(|o| input_str(o, &["command", "query", "pattern"]))
                        .unwrap_or("");
                    clip_text(&redact_hook_text(raw_hint), 45)
                };
                let label = tool.as_deref().unwrap_or("Tool");
                if hint.is_empty() {
                    label.to_string()
                } else {
                    format!("{label} {hint}")
                }
            }
        }
        "PostToolUseFailure" => {
            let err = extracted_error.as_deref().unwrap_or("tool_error");
            let prefix = match tool.as_deref() {
                Some(t) => format!("Tool failed: {t} — {err}"),
                None => format!("Tool failed: {err}"),
            };
            clip_text(&prefix, 110)
        }
        "StopFailure" => {
            let err = extracted_error.as_deref().unwrap_or("agent_error");
            clip_text(&format!("Error: {err}"), 120)
        }
        "StopCancelled" => {
            let detail = detail_raw
                .as_deref()
                .map(redact_hook_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "cancelled".to_string());
            clip_text(&format!("Cancelled: {detail}"), 90)
        }
        "Stop" => "Turn completed".to_string(),
        "Notification" => {
            let ntype = req
                .notification_type
                .as_deref()
                .map(redact_hook_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "attention".to_string());
            let msg = detail_raw
                .as_deref()
                .map(redact_hook_text)
                .filter(|s| !s.is_empty())
                .map(|s| clip_text(&s, 60));
            let text = match msg {
                Some(m) if !m.eq_ignore_ascii_case(&ntype) => format!("{ntype} — {m}"),
                _ => ntype,
            };
            clip_text(&format!("Waiting: {text}"), 110)
        }
        "SessionStart" => "Session started".to_string(),
        "SessionEnd" => "Session ended".to_string(),
        "UserPromptSubmit" => "Prompt received".to_string(),
        other => other.to_string(),
    };

    HookSummary {
        tool,
        action: clip_text(&action, 120),
        error: extracted_error,
        notification_is_idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_hook_events_across_cli_formats() {
        assert_eq!(normalize_hook_event("PreToolUse"), Some("PreToolUse"));
        assert_eq!(normalize_hook_event("pre_tool_use"), Some("PreToolUse"));
        assert_eq!(normalize_hook_event("post-tool-use-failure"), Some("PostToolUseFailure"));
        assert_eq!(normalize_hook_event("stop_failure"), Some("StopFailure"));
        assert_eq!(normalize_hook_event("STOP"), Some("Stop"));
        assert_eq!(normalize_hook_event("bogus_event"), None);
        assert_eq!(normalize_hook_event("   "), None);
    }

    #[test]
    fn redacts_secrets_and_tokens() {
        let auth_hdr = format!("curl -H \"Authorization: Bearer {}\"", ["abc", "def1234567890xyz"].concat());
        assert_eq!(
            redact_hook_text(&auth_hdr),
            "curl -H \"Authorization: Bearer [REDACTED]\""
        );

        let api_cmd = format!(
            "API_KEY={} https://alice:s3cr3t@example.com/v1 --token=mysecret99",
            ["sk-", "live1234567890abcdef"].concat()
        );
        let cleaned = redact_hook_text(&api_cmd);
        assert!(!cleaned.contains("live1234567890abcdef"));
        assert!(!cleaned.contains("s3cr3t"));
        assert!(!cleaned.contains("mysecret99"));
        assert!(cleaned.contains("API_KEY=[REDACTED]"));
        assert!(cleaned.contains("https://[REDACTED]@example.com/v1"));
        assert!(cleaned.contains("--token=[REDACTED]"));
    }

    #[test]
    fn detects_spinner_noise() {
        assert!(is_spinner_noise("Thinking..."));
        assert!(is_spinner_noise("⠋ Waiting for response… (12s)"));
        assert!(is_spinner_noise("Thinking - Implement #118"));
        assert!(!is_spinner_noise("Edit server.rs"));
        assert!(!is_spinner_noise("Running cargo test --workspace"));
    }

    #[test]
    fn summarizes_tool_use_without_leaking_paths_or_secrets() {
        let req = HookIngestRequest {
            event: Some("PreToolUse".into()),
            tool_name: Some("Edit".into()),
            tool_input: Some(json!({ "file_path": "/workspace/proj/src/server.rs" })),
            ..Default::default()
        };
        let sum = extract_hook_summary("PreToolUse", &req);
        assert_eq!(sum.action, "Edit src/server.rs");

        let fail_req = HookIngestRequest {
            event: Some("StopFailure".into()),
            error: Some(json!("rate_limit")),
            error_details: Some(format!("429 token={}", ["ghp_", "99887766554433221100"].concat())),
            ..Default::default()
        };
        let fail_sum = extract_hook_summary("StopFailure", &fail_req);
        assert!(fail_sum.action.starts_with("Error: rate_limit"));
        assert!(!fail_sum.action.contains("99887766554433221100"));
        assert!(fail_sum.error.as_deref().unwrap().contains("[REDACTED]"));
    }
}
