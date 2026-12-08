use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use omode_common::{expand_home, home_dir};
use regex::{Regex, RegexBuilder};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub rule: String,
    pub r#match: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicScanReport {
    pub scanned_files: usize,
    pub extra_rules: usize,
    pub findings: Vec<Finding>,
}

struct ContentRule {
    name: String,
    regex: Regex,
    allow_match: fn(&str) -> bool,
}

fn allow_none(_: &str) -> bool {
    false
}

fn allow_email(m: &str) -> bool {
    m.to_ascii_lowercase().ends_with("@example.com")
}

fn allow_loopback_ip(m: &str) -> bool {
    m == "127.0.0.1" || m == "0.0.0.0"
}

fn allow_placeholder_user(m: &str) -> bool {
    let lower = m.to_ascii_lowercase();
    let user = lower
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    user.starts_with('<') || user == "example" || user == "user"
}

fn build_content_rules(extra_terms: &[String]) -> Vec<ContentRule> {
    let mut rules = vec![
        ContentRule {
            name: "api-token".into(),
            regex: Regex::new(r"\b(?:gho|ghp|ghu|ghs|ghr)_[A-Za-z0-9_]{20,}\b").unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "openai-xai-key".into(),
            regex: Regex::new(r"\b(?:sk|xai)-[A-Za-z0-9_-]{20,}\b").unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "aws-access-key".into(),
            regex: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "private-key-block".into(),
            regex: Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "bearer-secret".into(),
            regex: Regex::new(r"\bBearer\s+[A-Za-z0-9._-]{20,}\b").unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "email-address".into(),
            regex: Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(),
            allow_match: allow_email,
        },
        ContentRule {
            name: "non-loopback-ipv4".into(),
            regex: Regex::new(
                r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b",
            )
            .unwrap(),
            allow_match: allow_loopback_ip,
        },
        ContentRule {
            name: "unix-home-path".into(),
            regex: Regex::new(r"/(?:home|Users)/[A-Za-z0-9._<>-]+").unwrap(),
            allow_match: allow_placeholder_user,
        },
        ContentRule {
            name: "windows-home-path".into(),
            regex: RegexBuilder::new(r"[A-Za-z]:\\Users\\[A-Za-z0-9._<>-]+")
                .case_insensitive(true)
                .build()
                .unwrap(),
            allow_match: allow_placeholder_user,
        },
        ContentRule {
            name: "wsl-unc-path".into(),
            regex: RegexBuilder::new(r#"\\\\wsl\.localhost\\[^\s"'`]+"#)
                .case_insensitive(true)
                .build()
                .unwrap(),
            allow_match: allow_none,
        },
        ContentRule {
            name: "mnt-windows-user-path".into(),
            regex: RegexBuilder::new(r"/mnt/[a-z]/Users/[A-Za-z0-9._<>-]+")
                .case_insensitive(true)
                .build()
                .unwrap(),
            allow_match: allow_placeholder_user,
        },
    ];

    for term in extra_terms {
        if let Ok(re) = RegexBuilder::new(&regex::escape(term))
            .case_insensitive(true)
            .build()
        {
            rules.push(ContentRule {
                name: "local-denylist".into(),
                regex: re,
                allow_match: allow_none,
            });
        }
    }
    rules
}

fn forbidden_filename_rules() -> Vec<Regex> {
    vec![
        RegexBuilder::new(r"(^|/)\.state/").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"(^|/)backups/").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"\.db(?:-wal|-shm)?$").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"(^|/)local\.json$").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"\.local\.json$").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"(^|/)\.env(?:\..+)?$").case_insensitive(true).build().unwrap(),
        RegexBuilder::new(r"\.(?:pem|key|p12|pfx)$").case_insensitive(true).build().unwrap(),
    ]
}

pub fn load_extra_denylist(explicit: Option<&Path>) -> Vec<String> {
    let candidate = explicit
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("OMODE_DENYLIST_FILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|s| expand_home(&s))
        })
        .unwrap_or_else(|| home_dir().join(".o-mode").join("public-denylist.txt"));

    if !candidate.exists() {
        return Vec::new();
    }
    fs::read_to_string(&candidate)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn list_candidate_files(root: &Path) -> Vec<String> {
    if let Ok(out) = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .current_dir(root)
        .output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
    }

    let mut files = Vec::new();
    walk_dir(root, root, &mut files);
    files
}

fn walk_dir(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk_dir(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

pub fn scan_directory(root: &Path, extra_terms: &[String]) -> PublicScanReport {
    let files = list_candidate_files(root);
    let fname_rules = forbidden_filename_rules();
    let content_rules = build_content_rules(extra_terms);
    let mut findings = Vec::new();

    for rel in &files {
        if fname_rules.iter().any(|re| re.is_match(rel)) {
            findings.push(Finding {
                file: rel.clone(),
                line: 0,
                rule: "forbidden-filename".into(),
                r#match: rel.clone(),
            });
        }

        let full = root.join(rel);
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.contains(&0) {
            continue; // skip binary files
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            for rule in &content_rules {
                for m in rule.regex.find_iter(line) {
                    let s = m.as_str();
                    if (rule.allow_match)(s) {
                        continue;
                    }
                    findings.push(Finding {
                        file: rel.clone(),
                        line: idx + 1,
                        rule: rule.name.clone(),
                        r#match: s.chars().take(80).collect(),
                    });
                }
            }
        }
    }

    PublicScanReport {
        scanned_files: files.len(),
        extra_rules: extra_terms.len(),
        findings,
    }
}
