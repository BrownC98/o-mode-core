use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use omode_common::{
    CrossViewResponse, IssueTracking, Question, RuntimeAgent, Todo, TodoLiveness, TrackingAlert,
};
use serde_json::{Value, json};

use crate::db::HubError;
use crate::server::AppState;

use super::{
    SelectOption, Tone, UiContext, UiNode, act_client, act_set, act_set_many, empty_card,
    pct_encode_query, rel_time, short_agent, short_doc_label, text_node,
};

struct ProjectMeta {
    runtimes: Vec<String>,
    projects: Vec<String>,
    project: String,
    loc: String,
}

struct LiveInfo {
    kind: &'static str,
    urgency: u8,
    label: String,
    stale_min: i64,
    age_secs: i64,
}

struct DynamicStages {
    past: Vec<String>,
    cur: Vec<String>,
    next: Vec<String>,
    has: bool,
    k: &'static str,
    done_n: usize,
    total: usize,
}

fn proj_color(name: &str) -> &'static str {
    match name {
        "o-mode-core" => "#4fb3bf",
        "Herdr" | "o-mode" => "#c38b2b",
        "Paseo" => "#b07fd6",
        "Loom" => "#5aa37e",
        "Orca" => "#6fa8dc",
        "기타" => "#7c828c",
        _ => {
            const PAL: &[&str] = &[
                "#6fa8dc", "#4fb3bf", "#b07fd6", "#5aa37e", "#c38b2b", "#d98c5f", "#7f98c7",
                "#9d85c4",
            ];
            let mut h: i32 = 0;
            for b in name.bytes() {
                h = h.wrapping_shl(5).wrapping_sub(h).wrapping_add(b as i32);
            }
            PAL[h.unsigned_abs() as usize % PAL.len()]
        }
    }
}

fn status_dot_color(kind: &str) -> &'static str {
    match kind {
        "closed" => "#6fbf8a",
        "err" | "idl" | "ask" => "#ef7d73",
        "stl" => "#e3b341",
        _ => "#e5923f",
    }
}

fn clean_proj_segment(raw: &str) -> String {
    let norm = raw.replace('\\', "/");
    let norm = norm.trim_end_matches('/');
    let lower = norm.to_ascii_lowercase();
    if lower.contains("herdr-app/mods/o-mode")
        || lower.ends_with("/herdr")
        || lower.ends_with("/herdr-app")
    {
        return "Herdr".to_string();
    }
    if lower.ends_with("/o-mode-core") {
        return "o-mode-core".to_string();
    }
    if lower.contains("paseo") {
        return "Paseo".to_string();
    }
    if lower.ends_with("/loom") {
        return "Loom".to_string();
    }
    if lower.ends_with("/orca") {
        return "Orca".to_string();
    }
    if lower.contains("/worktrees/") {
        return String::new();
    }
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2 && matches!(parts[0].to_ascii_lowercase().as_str(), "users" | "home") {
        return String::new();
    }
    if parts.len() == 3
        && parts[0].ends_with(':')
        && matches!(parts[1].to_ascii_lowercase().as_str(), "users" | "home")
    {
        return String::new();
    }
    let seg = parts.last().copied().unwrap_or("");
    if seg.is_empty() || seg == "~" || seg.len() > 32 {
        return String::new();
    }
    seg.to_string()
}

fn infer_title_project(title: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        return String::new();
    }
    if let Some(rest) = t.strip_prefix('[')
        && let Some((inside, _)) = rest.split_once(']')
        && (2..=28).contains(&inside.len())
        && inside
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return inside.to_string();
    }
    let low = t.to_ascii_lowercase();
    if low.contains("o-mode-core") || low.contains("omode-hub") || low.contains("omode-cli") {
        return "o-mode-core".to_string();
    }
    for (kw, label) in [
        ("herdr", "Herdr"),
        ("paseo", "Paseo"),
        ("loom", "Loom"),
        ("orca", "Orca"),
        ("o-mode", "o-mode"),
    ] {
        if low.starts_with(kw) {
            return label.to_string();
        }
    }
    if let Some(first) = t
        .split(|c: char| c.is_whitespace() || c == ':' || c == '/')
        .next()
        && first.len() >= 3
        && first.len() <= 24
        && first.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        let up = first.to_ascii_uppercase();
        let skip = matches!(
            up.as_str(),
            "API"
                | "PDF"
                | "SQL"
                | "HTTP"
                | "SSE"
                | "JSON"
                | "HTML"
                | "CSS"
                | "UI"
                | "UX"
                | "CLI"
                | "MCP"
                | "WSL"
                | "WIN"
                | "E2E"
                | "MOCK"
                | "DEC"
                | "RPT"
                | "FIX"
                | "ADD"
                | "TEST"
                | "WIP"
                | "TODO"
                | "BUG"
                | "FEAT"
        );
        if !skip {
            return first.to_string();
        }
    }
    if low.contains("herdr") {
        return "Herdr".to_string();
    }
    if low.contains("paseo") {
        return "Paseo".to_string();
    }
    if low.contains("o-mode") {
        return "o-mode".to_string();
    }
    String::new()
}

fn find_agent<'a>(uri: &str, agents: &'a [&RuntimeAgent]) -> Option<&'a RuntimeAgent> {
    agents.iter().copied().find(|a| {
        a.uri == uri
            || a.address.as_deref() == Some(uri)
            || a.address
                .as_deref()
                .is_some_and(|addr| format!("herdr://{addr}") == uri)
    })
}

fn role_kr(role: &str) -> &str {
    match role.trim() {
        "lead" | "root" => "루트",
        "planner" => "플래너",
        "designer" => "디자이너",
        "reviewer" => "리뷰어",
        "inquiry-resolver" => "문의 담당",
        other => other,
    }
}

fn agent_who_label(uri: &str, agents: &[&RuntimeAgent]) -> String {
    let short = short_agent(Some(uri));
    if let Some(ag) = find_agent(uri, agents)
        && let Some(role) = ag.role.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        return format!("{short} · {}", role_kr(role));
    }
    short
}

fn infer_project_meta(iss: &IssueTracking, agents: &[&RuntimeAgent]) -> ProjectMeta {
    let mut uris: Vec<String> = Vec::new();
    for t in iss.working.iter().chain(&iss.remaining).chain(&iss.done) {
        if let Some(ref a) = t.agent {
            uris.push(a.clone());
        }
    }
    if let Some(ref by) = iss.by {
        uris.push(by.clone());
    }
    let mut rt_set: Vec<String> = Vec::new();
    let mut proj_list: Vec<String> = Vec::new();
    let mut add_proj = |p: String| {
        let trimmed = p.trim();
        if !trimmed.is_empty()
            && !proj_list
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            proj_list.push(trimmed.to_string());
        }
    };
    let mut has_wsl = false;
    let mut has_win = false;

    for u in &uris {
        let low = u.to_ascii_lowercase();
        for rt in ["herdr", "paseo", "loom", "orca"] {
            if low.starts_with(&format!("{rt}://")) && !rt_set.iter().any(|r| r == rt) {
                rt_set.push(rt.to_string());
            }
        }
        if low.starts_with("wsl/") || low.contains("//wsl/") {
            has_wsl = true;
        } else if low.starts_with("herdr://t") || (low.starts_with('t') && !low.contains('/')) {
            has_win = true;
        }
        if let Some(ag) = find_agent(u, agents) {
            if !ag.runtime.is_empty() && !rt_set.contains(&ag.runtime) {
                rt_set.push(ag.runtime.clone());
            }
            if let Some(where_str) = ag
                .meta
                .as_ref()
                .and_then(|m| m.get("where"))
                .and_then(Value::as_str)
                && let Some(w0) = where_str.split('/').next().map(str::trim)
                && !w0.is_empty()
                && w0 != "~"
                && w0.len() <= 28
            {
                add_proj(w0.to_string());
            }
            if let Some(ref p_raw) = ag.project {
                let p = clean_proj_segment(p_raw);
                add_proj(p);
                if p_raw.starts_with('/') {
                    has_wsl = true;
                } else if p_raw.len() >= 3
                    && p_raw.as_bytes()[0].is_ascii_alphabetic()
                    && p_raw.as_bytes()[1] == b':'
                {
                    has_win = true;
                }
            }
        }
    }
    drop(add_proj);
    if proj_list.is_empty() {
        let tp = infer_title_project(&iss.title);
        if !tp.is_empty() {
            proj_list.push(tp);
        }
    }
    if proj_list.is_empty() {
        proj_list.push("기타".to_string());
    }
    let loc = if has_wsl && has_win {
        "WSL + Windows".to_string()
    } else if has_wsl {
        "WSL".to_string()
    } else if has_win {
        "Windows".to_string()
    } else {
        rt_set.first().cloned().unwrap_or_default()
    };
    let project = proj_list[0].clone();
    ProjectMeta {
        runtimes: rt_set,
        projects: proj_list,
        project,
        loc,
    }
}

fn ts_ms(iso: Option<&str>) -> i64 {
    iso.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

fn age_secs(iso: Option<&str>) -> i64 {
    iso.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_seconds().max(0))
        .unwrap_or(0)
}

fn fmt_dur(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}초")
    } else if secs < 3600 {
        format!("{}분", secs / 60)
    } else if secs < 86400 {
        format!("{}시간", secs / 3600)
    } else {
        format!("{}일", secs / 86400)
    }
}

fn todo_error_reason(t: &Todo) -> Option<String> {
    let ev = t.evidence.as_ref()?;
    ev.extra
        .get("error_reason")
        .or_else(|| ev.extra.get("error"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn todo_urgency(t: &Todo, alerts: Option<&HashMap<i64, &TrackingAlert>>) -> u8 {
    if t.state == "done" {
        return 20;
    }
    if t.state != "doing" && t.state != "ask" {
        return 15;
    }
    let al = alerts.and_then(|m| m.get(&t.n)).copied();
    let is_err = t.liveness == Some(TodoLiveness::Errored)
        || al.is_some_and(|a| a.kind == "errored")
        || todo_error_reason(t).is_some();
    if is_err {
        return 0;
    }
    if t.liveness == Some(TodoLiveness::UnreportedIdle)
        || al.is_some_and(|a| a.kind == "unreported_idle")
    {
        return 1;
    }
    if t.liveness == Some(TodoLiveness::Stalled) || al.is_some_and(|a| a.kind == "stalled") {
        return 2;
    }
    if t.state == "ask" || t.liveness == Some(TodoLiveness::WaitingHuman) {
        return 3;
    }
    9
}

fn todo_live_info(
    t: &Todo,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    stale_sec: i64,
) -> Option<LiveInfo> {
    let r = todo_urgency(t, alerts);
    let ts = t.last_heartbeat.as_deref().or(Some(t.updated.as_str()));
    let age = age_secs(ts);
    let al = alerts.and_then(|m| m.get(&t.n)).copied();
    match r {
        0 => Some(LiveInfo {
            kind: "err",
            urgency: 0,
            label: format!("⚠ 오류 · {}", rel_time(ts)),
            stale_min: 0,
            age_secs: age,
        }),
        1 => Some(LiveInfo {
            kind: "idl",
            urgency: 1,
            label: "⚠ 미보고 종료".to_string(),
            stale_min: 0,
            age_secs: age,
        }),
        2 => {
            let s_sec = al.and_then(|a| a.stale_sec).unwrap_or(age).max(stale_sec);
            let mins = (s_sec / 60).max(1);
            Some(LiveInfo {
                kind: "stl",
                urgency: 2,
                label: format!("⚠ 정체 {mins}분"),
                stale_min: mins,
                age_secs: s_sec,
            })
        }
        3 => Some(LiveInfo {
            kind: "ask",
            urgency: 3,
            label: format!("? 답 기다림 {}", fmt_dur(age)),
            stale_min: 0,
            age_secs: age,
        }),
        _ if t.state == "doing" => Some(LiveInfo {
            kind: "act",
            urgency: 9,
            label: format!("● 실행 중 · {}", rel_time(ts)),
            stale_min: 0,
            age_secs: age,
        }),
        _ => None,
    }
}

fn live_tone(k: &str) -> Tone {
    match k {
        "err" | "idl" | "ask" => Tone::Bad,
        "stl" => Tone::Warn,
        "act" => Tone::Ok,
        _ => Tone::Default,
    }
}

fn dot_for(t: &Todo, live: Option<&LiveInfo>) -> &'static str {
    if t.state == "done" {
        "done"
    } else if t.state == "ask" {
        "blocked"
    } else if t.state != "doing" {
        "idle"
    } else if let Some(l) = live {
        match l.kind {
            "err" | "idl" => "gone",
            "stl" => "warn",
            "ask" => "blocked",
            _ => "working",
        }
    } else {
        "working"
    }
}

fn issue_attention<'a>(
    iss: &'a IssueTracking,
    alerts: Option<&HashMap<i64, &'a TrackingAlert>>,
    stale_sec: i64,
) -> Option<(Option<&'a Todo>, LiveInfo)> {
    if iss.status == "closed" {
        return None;
    }
    let mut best: Option<(Option<&Todo>, LiveInfo)> = None;
    for t in &iss.working {
        if let Some(info) = todo_live_info(t, alerts, stale_sec)
            && info.urgency < 9
            && best.as_ref().is_none_or(|(_, b)| info.urgency < b.urgency)
        {
            best = Some((Some(t), info));
        }
    }
    if best.is_none() && iss.ask_count > 0 {
        best = Some((
            iss.working.first(),
            LiveInfo {
                kind: "ask",
                urgency: 3,
                label: "? 답 기다림".to_string(),
                stale_min: 0,
                age_secs: 0,
            },
        ));
    }
    best
}

fn find_question(iss_id: i64, todo_n: i64, questions: &[Question]) -> Option<&Question> {
    questions
        .iter()
        .find(|q| q.issue == Some(iss_id) && q.todo == Some(todo_n))
        .or_else(|| questions.iter().find(|q| q.issue == Some(iss_id)))
}

fn uniq_push(out: &mut Vec<String>, s: &str) {
    let trimmed = s.trim();
    if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn sort_dones_chrono(iss: &IssueTracking) -> Vec<&Todo> {
    let mut v: Vec<&Todo> = iss.done.iter().collect();
    v.sort_by_key(|t| {
        (
            ts_ms(
                Some(t.updated.as_str())
                    .filter(|s| !s.is_empty())
                    .or(t.last_heartbeat.as_deref()),
            ),
            t.n,
        )
    });
    v
}

fn sort_actives_urgency<'a>(
    iss: &'a IssueTracking,
    alerts: Option<&HashMap<i64, &'a TrackingAlert>>,
) -> Vec<&'a Todo> {
    let mut v: Vec<&Todo> = iss.working.iter().collect();
    v.sort_by(|a, b| {
        let ua = todo_urgency(a, alerts);
        let ub = todo_urgency(b, alerts);
        ua.cmp(&ub)
            .then_with(|| {
                let da = ts_ms(a.last_heartbeat.as_deref().or(Some(a.updated.as_str())));
                let db = ts_ms(b.last_heartbeat.as_deref().or(Some(b.updated.as_str())));
                db.cmp(&da)
            })
            .then_with(|| a.n.cmp(&b.n))
    });
    v
}

fn sort_remaining(iss: &IssueTracking) -> Vec<&Todo> {
    let mut v: Vec<&Todo> = iss.remaining.iter().collect();
    v.sort_by_key(|t| t.n);
    v
}

/// D6=1: Agent-authored dynamic stage strip derived from todo phases (or sub-steps fallback).
fn compute_dynamic_stages(
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    stale_sec: i64,
) -> DynamicStages {
    let d_list = sort_dones_chrono(iss);
    let a_list = sort_actives_urgency(iss, alerts);
    let t_list = sort_remaining(iss);
    let total = d_list.len() + a_list.len() + t_list.len();
    let att_k = issue_attention(iss, alerts, stale_sec)
        .map(|(_, i)| i.kind)
        .unwrap_or("");

    let mut cur = Vec::new();
    for t in &a_list {
        if let Some(ref p) = t.phase {
            uniq_push(&mut cur, p);
        }
    }
    let mut past = Vec::new();
    for t in &d_list {
        if let Some(ref p) = t.phase
            && !cur.iter().any(|c| c == p.trim())
        {
            uniq_push(&mut past, p);
        }
    }
    for t in &a_list {
        if let Some(arr) = t
            .extra
            .get("phase_history")
            .or_else(|| t.extra.get("phaseHistory"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(s) = item.as_str()
                    && !cur.iter().any(|c| c == s.trim())
                {
                    uniq_push(&mut past, s);
                }
            }
        }
    }
    let mut next = Vec::new();
    for t in &t_list {
        if let Some(ref p) = t.phase {
            let pt = p.trim();
            if !cur.iter().any(|c| c == pt) && !past.iter().any(|x| x == pt) {
                uniq_push(&mut next, pt);
            }
        }
    }

    if !(past.is_empty() && cur.is_empty() && next.is_empty()) {
        return DynamicStages {
            past,
            cur,
            next,
            has: true,
            k: att_k,
            done_n: d_list.len(),
            total,
        };
    }

    // Fallback: explicit multi-step sub-steps
    let mut s_past = Vec::new();
    let mut s_cur = Vec::new();
    let mut s_next = Vec::new();
    for t in &a_list {
        if let Some(ref steps) = t.steps
            && steps.len() >= 2
        {
            let mut picked = false;
            for st in steps {
                if st.done {
                    uniq_push(&mut s_past, &st.text);
                } else if !picked {
                    uniq_push(&mut s_cur, &st.text);
                    picked = true;
                } else {
                    uniq_push(&mut s_next, &st.text);
                }
            }
        }
    }
    s_cur.retain(|x| !s_past.contains(x));
    s_next.retain(|x| !s_past.contains(x) && !s_cur.contains(x));
    let has = !(s_past.is_empty() && s_cur.is_empty() && s_next.is_empty());
    DynamicStages {
        past: s_past,
        cur: s_cur,
        next: s_next,
        has,
        k: att_k,
        done_n: d_list.len(),
        total,
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}

fn keyed_text(key: impl Into<String>, text: impl Into<String>, tone: Option<Tone>) -> UiNode {
    UiNode::Text {
        key: Some(key.into()),
        text: text.into(),
        variant: Some("body".to_string()),
        tone,
        bold: false,
        clamp: None,
        pre: false,
    }
}

fn keyed_badge(
    key: impl Into<String>,
    label: impl Into<String>,
    tone: Option<Tone>,
    mono: bool,
) -> UiNode {
    UiNode::Badge {
        key: Some(key.into()),
        label: label.into(),
        tone,
        dot: false,
        color: None,
        mono,
    }
}

fn go_terminal_btn(uri: &str) -> UiNode {
    UiNode::Button {
        key: Some("ox_cta:pri".to_string()),
        label: "터미널 열기".to_string(),
        variant: Some("primary".to_string()),
        size: Some("sm".to_string()),
        pressed: false,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action: act_client("focus_agent", json!({ "uri": uri })),
    }
}

fn open_question_btn(q: Option<&Question>) -> UiNode {
    let label = match q {
        Some(q) => format!("질문 열기 · Q{}", q.id),
        None => "질문 열기".to_string(),
    };
    UiNode::Button {
        key: Some("ox_cta:pri".to_string()),
        label,
        variant: Some("primary".to_string()),
        size: Some("sm".to_string()),
        pressed: false,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action: act_set("tab", json!("questions")),
    }
}

fn fold_check_btn(iss_id: i64) -> UiNode {
    UiNode::Button {
        key: Some("ox_cta:def".to_string()),
        label: "펼쳐서 확인".to_string(),
        variant: Some("default".to_string()),
        size: Some("sm".to_string()),
        pressed: false,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action: act_set(&format!("open:{iss_id}"), json!(true)),
    }
}

fn who_chip_node(uri: Option<&str>, dot: &str, agents: &[&RuntimeAgent]) -> UiNode {
    if let Some(u) = uri.filter(|s| !s.trim().is_empty()) {
        let short = short_agent(Some(u));
        UiNode::Button {
            key: Some(format!("ox_who:{dot}:{short}")),
            label: agent_who_label(u, agents),
            variant: Some("chip".to_string()),
            size: Some("sm".to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: None,
            action: act_client("focus_agent", json!({ "uri": u })),
        }
    } else {
        keyed_text("ox_who_none", "담당 없음", Some(Tone::Muted))
    }
}

fn worktree_chip(t: &Todo) -> Option<UiNode> {
    let ev = t.evidence.as_ref()?;
    let mut label = String::new();
    if let Some(wt) = ev.extra.get("worktree").and_then(Value::as_str) {
        let norm = wt.replace('\\', "/");
        if let Some(seg) = norm.trim_end_matches('/').split('/').next_back() {
            label = seg.to_string();
        }
    } else if let Some(ref br) = ev.branch
        && (br != "main" || ev.files_changed.unwrap_or(0) > 0)
    {
        label = br.clone();
    }
    let fc = ev.files_changed.unwrap_or(0);
    if fc > 0 {
        if label.is_empty() {
            label = format!("+{fc}파일");
        } else {
            label = format!("{label} · +{fc}파일");
        }
    }
    if label.is_empty() {
        None
    } else {
        Some(keyed_badge("ix_wt", label, Some(Tone::Muted), true))
    }
}

fn evidence_chip_nodes(t: &Todo, is_active: bool) -> Vec<UiNode> {
    let Some(ev) = t.evidence.as_ref() else {
        return Vec::new();
    };
    let mut chips: Vec<UiNode> = Vec::new();
    if !is_active && let Some(ref c) = ev.commit {
        chips.push(keyed_badge(
            "ox_ev:commit",
            format!("commit {}", truncate(c, 9)),
            None,
            true,
        ));
    }
    if let Some(ref tests) = ev.tests {
        let low = tests.to_ascii_lowercase();
        let ok = low.contains("pass")
            || low.contains("ok")
            || tests.contains("통과")
            || low.contains("0 failed");
        chips.push(keyed_badge(
            if ok { "ox_ev:pass" } else { "ox_ev:test" },
            truncate(tests, 68),
            if ok { Some(Tone::Ok) } else { None },
            true,
        ));
    }
    if !is_active
        && let Some(ref br) = ev.branch
        && br != "main"
    {
        chips.push(keyed_badge(
            "ox_ev:branch",
            format!("branch:{br}"),
            None,
            true,
        ));
    }
    if !is_active
        && let Some(fc) = ev.files_changed
        && fc > 0
    {
        chips.push(keyed_badge(
            "ox_ev:files",
            format!("files:+{fc}"),
            None,
            true,
        ));
    }
    if let Some(doc) = ev
        .extra
        .get("doc")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let doc_label = short_doc_label(doc);
        chips.push(UiNode::Button {
            key: Some("ox_ev:doc".to_string()),
            label: format!("{doc_label} ↗"),
            variant: Some("chip".to_string()),
            size: Some("sm".to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: Some(Tone::Info),
            action: act_client(
                "open_url",
                json!({
                    "url": format!("/doc?p={}", pct_encode_query(doc)),
                    "path": doc,
                    "doc_id": doc_label
                }),
            ),
        });
    }
    if let Some(ref url) = ev.url {
        chips.push(keyed_badge(
            "ox_ev:doc",
            truncate(url, 48),
            Some(Tone::Info),
            true,
        ));
    }
    if !is_active && let Some(err) = todo_error_reason(t) {
        chips.push(keyed_badge(
            "ox_ev:err",
            format!("error:{}", truncate(&err, 60)),
            Some(Tone::Bad),
            true,
        ));
    }
    chips
}

fn evidence_chips(t: &Todo, is_active: bool) -> Option<UiNode> {
    let chips = evidence_chip_nodes(t, is_active);
    if chips.is_empty() {
        None
    } else {
        Some(UiNode::Stack {
            key: Some("ox_evs".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: chips,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn render_todo_card(
    ctx: &UiContext,
    t: &Todo,
    iss_id: i64,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
    is_parallel: bool,
) -> UiNode {
    let live = todo_live_info(t, alerts, stale_sec);
    let al = alerts.and_then(|m| m.get(&t.n)).copied();
    let is_err =
        live.as_ref().is_some_and(|l| l.kind == "err") || t.liveness == Some(TodoLiveness::Errored);
    let is_ask = live.as_ref().is_some_and(|l| l.kind == "ask")
        || t.state == "ask"
        || t.liveness == Some(TodoLiveness::WaitingHuman);
    let is_idl = live.as_ref().is_some_and(|l| l.kind == "idl");
    let is_stl = live.as_ref().is_some_and(|l| l.kind == "stl");

    let state_cls = if is_ask { "ask" } else { "doing" };
    let live_mod = if is_err {
        "err"
    } else if is_idl {
        "idl"
    } else if is_stl {
        "stl"
    } else {
        ""
    };

    let (bd_label, tone) = if is_ask {
        ("? 답 필요", Tone::Bad)
    } else {
        ("◐ 작업 중", Tone::Warn)
    };

    let mut header_row = vec![
        keyed_badge(format!("ox_bd:{state_cls}"), bd_label, Some(tone), false),
        keyed_badge("ox_n", format!("#{}", t.n), Some(Tone::Muted), true),
    ];
    if is_parallel && let Some(ref ph) = t.phase {
        header_row.push(keyed_badge("ox_ph", ph.clone(), Some(Tone::Accent), false));
    }
    let dot = dot_for(t, live.as_ref());
    header_row.push(who_chip_node(t.agent.as_deref(), dot, agents));

    let full_text = t.text.clone();
    let text_key = format!("full:{iss_id}:{}", t.n);
    let is_long = full_text.chars().count() > 70;
    let is_full = ctx.bool_val(&text_key, false);

    let mut body = vec![
        UiNode::Stack {
            key: Some("ox_tdh".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: header_row,
        },
        UiNode::Text {
            key: Some("ox_tx".to_string()),
            text: full_text,
            variant: Some("body".to_string()),
            tone: None,
            bold: false,
            clamp: if is_long && !is_full { Some(2) } else { None },
            pre: false,
        },
    ];
    if is_long {
        body.push(UiNode::Button {
            key: Some("ox_lk".to_string()),
            label: if is_full { "접기" } else { "전체 보기" }.to_string(),
            variant: Some("link".to_string()),
            size: Some("sm".to_string()),
            pressed: is_full,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: Some(Tone::Accent),
            action: act_set(&text_key, json!(!is_full)),
        });
    }

    if state_cls == "doing" {
        let mut live_children = Vec::new();
        let mut lr = Vec::new();
        if let Some(ref lv) = live {
            lr.push(keyed_badge(
                format!("ox_hp:{}", lv.kind),
                lv.label.clone(),
                Some(live_tone(lv.kind)),
                false,
            ));
        }
        if let Some(wt) = worktree_chip(t) {
            lr.push(wt);
        }
        if !lr.is_empty() {
            live_children.push(UiNode::Stack {
                key: Some("ix_lr2".to_string()),
                dir: "h".to_string(),
                gap: Some("xs".to_string()),
                wrap: true,
                align: Some("center".to_string()),
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: lr,
            });
        }
        let warn_reason = todo_error_reason(t).or_else(|| al.map(|a| a.reason.clone()));
        if is_err {
            let mut w = Vec::new();
            if let Some(ref r) = warn_reason {
                w.push(keyed_text("ox_code", r.clone(), Some(Tone::Bad)));
                w.push(keyed_text("ox_wtxt", "에서 멈췄습니다", Some(Tone::Bad)));
            } else {
                w.push(keyed_text(
                    "ox_wtxt",
                    "오류가 발생해 멈췄습니다.",
                    Some(Tone::Bad),
                ));
            }
            if let Some(ref ag) = t.agent {
                w.push(go_terminal_btn(ag));
            }
            live_children.push(UiNode::Stack {
                key: Some("ix_warn:bad".to_string()),
                dir: "h".to_string(),
                gap: Some("xs".to_string()),
                wrap: true,
                align: Some("center".to_string()),
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: w,
            });
        } else if is_stl {
            let threshold_min = (stale_sec / 60).max(1);
            let mut w = vec![keyed_text(
                "ox_wtxt",
                format!("{threshold_min}분 넘게 새 소식이 없습니다."),
                Some(Tone::Warn),
            )];
            if let Some(ref ag) = t.agent {
                w.push(go_terminal_btn(ag));
            }
            live_children.push(UiNode::Stack {
                key: Some("ix_warn:warn".to_string()),
                dir: "h".to_string(),
                gap: Some("xs".to_string()),
                wrap: true,
                align: Some("center".to_string()),
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: w,
            });
        } else if is_idl {
            live_children.push(UiNode::Stack {
                key: Some("ix_warn:bad".to_string()),
                dir: "h".to_string(),
                gap: Some("xs".to_string()),
                wrap: true,
                align: Some("center".to_string()),
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: vec![keyed_text(
                    "ox_wtxt",
                    "에이전트가 보고 없이 끝났습니다. 이 TODO 는 60초 뒤 루트로 돌아갑니다.",
                    Some(Tone::Bad),
                )],
            });
        }

        if let Some(ref steps) = t.steps
            && !steps.is_empty()
        {
            let done_n = steps.iter().filter(|s| s.done).count();
            let total_n = steps.len();
            let step_key = format!("step:{iss_id}:{}", t.n);
            let step_open = ctx.bool_val(&step_key, true);
            let mut cur_marked = false;
            let step_nodes: Vec<UiNode> = steps
                .iter()
                .map(|s| {
                    let (cls, st_tone) = if s.done {
                        ("d", Tone::Ok)
                    } else if !cur_marked {
                        cur_marked = true;
                        ("c", Tone::Warn)
                    } else {
                        ("r", Tone::Muted)
                    };
                    keyed_text(format!("ox_sl:{cls}"), s.text.clone(), Some(st_tone))
                })
                .collect();
            live_children.push(UiNode::Collapsible {
                key: Some(format!("step:{iss_id}:{}:{done_n}/{total_n}", t.n)),
                title: format!("{done_n}/{total_n} 하위 단계"),
                subtitle: None,
                open: step_open,
                tone: Some(Tone::Default),
                badge: None,
                badge_tone: None,
                color: None,
                header_extra: vec![],
                summary: vec![],
                on_toggle: act_set(&step_key, json!(!step_open)),
                children: step_nodes,
            });
        }
        if !live_children.is_empty() {
            body.push(UiNode::Stack {
                key: Some("ox_live".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: Some("sm".to_string()),
                tone: Some(Tone::Muted),
                indent: None,
                children: live_children,
            });
        }
    } else if state_cls == "ask" {
        let q = find_question(iss_id, t.n, questions);
        let mut lr = Vec::new();
        if let Some(ref lv) = live {
            lr.push(keyed_badge(
                "ox_hp:ask",
                lv.label.clone(),
                Some(Tone::Bad),
                false,
            ));
        }
        if let Some(q_item) = q
            && !q_item.text.trim().is_empty()
        {
            lr.push(keyed_text(
                "ox_note",
                truncate(q_item.text.trim(), 72),
                None,
            ));
        }
        lr.push(open_question_btn(q));
        body.push(UiNode::Stack {
            key: Some("ix_lr2".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: lr,
        });
    }

    if let Some(ev) = evidence_chips(t, true) {
        body.push(ev);
    }

    let card_key = if live_mod.is_empty() {
        format!("todo:{iss_id}:{}:{state_cls}", t.n)
    } else {
        format!("todo:{iss_id}:{}:{state_cls}:{live_mod}", t.n)
    };
    UiNode::Card {
        key: Some(card_key),
        title: None,
        subtitle: None,
        badge: None,
        badge_tone: None,
        tone: Some(if is_err || is_ask || is_idl {
            Tone::Bad
        } else {
            Tone::Warn
        }),
        header_extra: vec![],
        children: body,
    }
}

fn render_stage_strip(st: &DynamicStages) -> Option<UiNode> {
    if !st.has {
        return None;
    }
    let mut items: Vec<UiNode> = Vec::new();
    let past_slice: &[String] = if st.past.len() > 3 {
        items.push(keyed_text(
            "sg_more",
            format!("… {}단계 끝냄", st.past.len() - 2),
            Some(Tone::Muted),
        ));
        &st.past[st.past.len() - 2..]
    } else {
        &st.past
    };
    for p in past_slice {
        items.push(keyed_text("sg_past", p.clone(), Some(Tone::Ok)));
    }
    for (idx, c) in st.cur.iter().enumerate() {
        if idx > 0 {
            items.push(keyed_text("sg_par", "∥", Some(Tone::Muted)));
        }
        let k = if idx == 0 { st.k } else { "" };
        let glyph = if k == "ask" {
            "? "
        } else if !k.is_empty() {
            "! "
        } else {
            "● "
        };
        let t = if !k.is_empty() {
            live_tone(k)
        } else {
            Tone::Warn
        };
        items.push(keyed_badge(
            format!("sg_cur:{k}"),
            format!("{glyph}{c}"),
            Some(t),
            false,
        ));
    }
    if !st.next.is_empty() {
        let preview = st.next.iter().take(2).cloned().collect::<Vec<_>>().join(" › ");
        let extra = if st.next.len() > 2 {
            format!(" +{}", st.next.len() - 2)
        } else {
            String::new()
        };
        items.push(keyed_text(
            "sg_next",
            format!("{preview}{extra}"),
            Some(Tone::Muted),
        ));
    }
    items.push(keyed_badge(
        "ix_ratio",
        format!("{}/{}", st.done_n, st.total),
        Some(Tone::Default),
        true,
    ));
    Some(UiNode::Stack {
        key: Some("sg".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: true,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: items,
    })
}

fn render_timeline(
    ctx: &UiContext,
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
) -> UiNode {
    let dones = sort_dones_chrono(iss);
    let actives = sort_actives_urgency(iss, alerts);
    let remaining = sort_remaining(iss);
    let mut parts: Vec<UiNode> = Vec::new();

    let done_row = |t: &Todo| -> UiNode {
        let mut r_nodes = vec![UiNode::Stack {
            key: Some("tl_r1".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: vec![
                keyed_badge("ox_n", format!("#{}", t.n), Some(Tone::Muted), true),
                keyed_text("tl_tx", t.text.clone(), None),
            ],
        }];
        if let Some(ref sm) = t.summary
            && !sm.trim().is_empty()
        {
            r_nodes.push(keyed_text("tl_sm", sm.clone(), Some(Tone::Muted)));
        }
        let mut meta = Vec::new();
        if let Some(ev) = evidence_chips(t, false) {
            meta.push(ev);
        }
        let ag = short_agent(t.agent.as_deref());
        let tm = rel_time(
            Some(t.updated.as_str())
                .filter(|s| !s.is_empty())
                .or(t.last_heartbeat.as_deref()),
        );
        let meta_txt = if ag.is_empty() {
            tm
        } else {
            format!("{ag} · {tm}")
        };
        meta.push(keyed_text("tl_meta2", meta_txt, Some(Tone::Muted)));
        r_nodes.push(UiNode::Stack {
            key: Some("tl_r1".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: meta,
        });
        UiNode::Stack {
            key: Some(format!("tl_done:{}:{}", iss.id, t.n)),
            dir: "v".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: r_nodes,
        }
    };

    let done_fold_limit = if ctx.is_wide() { 3 } else { 2 };
    if !dones.is_empty() {
        if dones.len() > done_fold_limit {
            let older = &dones[..dones.len() - 1];
            let done_key = format!("done:{}", iss.id);
            let op = ctx.bool_val(&done_key, false);
            let first_hint = older[0]
                .phase
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&older[0].text);
            let older_nodes = if op {
                older.iter().map(|t| done_row(t)).collect()
            } else {
                vec![]
            };
            parts.push(UiNode::Collapsible {
                key: Some(format!("tl_done_fold:{}", iss.id)),
                title: format!("✓ {}건 완료", older.len()),
                subtitle: Some(if op {
                    "접기".to_string()
                } else {
                    format!("펼치기 · 처음: {}", truncate(first_hint, 40))
                }),
                open: op,
                tone: Some(Tone::Ok),
                badge: None,
                badge_tone: None,
                color: None,
                header_extra: vec![],
                summary: vec![],
                on_toggle: act_set(&done_key, json!(!op)),
                children: older_nodes,
            });
            parts.push(done_row(dones[dones.len() - 1]));
        } else {
            for t in &dones {
                parts.push(done_row(t));
            }
        }
    }

    if !actives.is_empty() {
        let doing_n = actives.iter().filter(|t| t.state == "doing").count();
        let ask_n = actives.len() - doing_n;
        if actives.len() >= 2 {
            let mut title = format!("병렬 실행 · {doing_n} 작업 중");
            if ask_n > 0 {
                title.push_str(&format!(" · {ask_n} 답 필요"));
            }
            let cards: Vec<UiNode> = actives
                .iter()
                .map(|t| {
                    render_todo_card(ctx, t, iss.id, alerts, questions, agents, stale_sec, true)
                })
                .collect();
            let par_container = UiNode::Stack {
                key: Some(format!("tl_par:{}", iss.id)),
                dir: "v".to_string(),
                gap: Some("sm".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: cards,
            };
            parts.push(UiNode::Card {
                key: Some(format!("tl_pb:{}", iss.id)),
                title: Some(title),
                subtitle: None,
                badge: Some(format!("병렬 {}", actives.len())),
                badge_tone: Some(Tone::Info),
                tone: Some(Tone::Warn),
                header_extra: vec![],
                children: vec![par_container],
            });
        } else {
            parts.push(UiNode::Stack {
                key: Some(format!("tl_act_one:{}", iss.id)),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: vec![
                    keyed_text("tl_act_hd", "작업 중", Some(Tone::Warn)),
                    render_todo_card(
                        ctx,
                        actives[0],
                        iss.id,
                        alerts,
                        questions,
                        agents,
                        stale_sec,
                        false,
                    ),
                ],
            });
        }
    }

    if !remaining.is_empty() {
        parts.push(keyed_text(
            format!("tl_rem_hd:{}", iss.id),
            format!("아직 안 한 일 {}", remaining.len()),
            Some(Tone::Muted),
        ));
        for t in &remaining {
            let mut r1_nodes = vec![
                keyed_badge("ox_n", format!("#{}", t.n), Some(Tone::Muted), true),
                keyed_text("tl_tx", t.text.clone(), None),
            ];
            if let Some(ref ph) = t.phase
                && !ph.trim().is_empty()
            {
                r1_nodes.push(keyed_badge("ox_ph", ph.clone(), Some(Tone::Accent), false));
            }
            let ag = short_agent(t.agent.as_deref());
            let wait_txt = t
                .extra
                .get("wait")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if ag.is_empty() {
                        "루트가 맡길 에이전트를 고릅니다".to_string()
                    } else {
                        "아직 시작하지 않았습니다".to_string()
                    }
                });
            parts.push(UiNode::Stack {
                key: Some(format!("tl_todo:{}:{}", iss.id, t.n)),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: vec![
                    UiNode::Stack {
                        key: Some("tl_r1".to_string()),
                        dir: "h".to_string(),
                        gap: Some("xs".to_string()),
                        wrap: true,
                        align: None,
                        justify: None,
                        pad: None,
                        tone: None,
                        indent: None,
                        children: r1_nodes,
                    },
                    UiNode::Stack {
                        key: Some("tl_r1".to_string()),
                        dir: "h".to_string(),
                        gap: Some("xs".to_string()),
                        wrap: true,
                        align: None,
                        justify: None,
                        pad: None,
                        tone: None,
                        indent: None,
                        children: vec![
                            keyed_text(
                                "tl_meta2",
                                if ag.is_empty() {
                                    "담당 없음".to_string()
                                } else {
                                    ag
                                },
                                Some(Tone::Muted),
                            ),
                            keyed_text("tl_sm", wait_txt, Some(Tone::Muted)),
                        ],
                    },
                ],
            });
        }
    }

    if parts.is_empty() {
        text_node("등록된 TODO가 없습니다.", Some("muted"), Some(Tone::Muted))
    } else {
        UiNode::Stack {
            key: Some("tl".to_string()),
            dir: "v".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: parts,
        }
    }
}

fn attention_line_nodes(
    t: &Todo,
    lv: &LiveInfo,
    iss_id: i64,
    questions: &[Question],
    include_agent_suffix: bool,
) -> Vec<UiNode> {
    let mut row = Vec::new();
    match lv.kind {
        "err" => {
            row.push(keyed_text("ix_b", "⚠ 오류", Some(Tone::Bad)));
            if let Some(err) = todo_error_reason(t) {
                row.push(keyed_text("ox_code", truncate(&err, 56), Some(Tone::Bad)));
            } else if !t.text.trim().is_empty() {
                row.push(keyed_text("ix_s", truncate(t.text.trim(), 48), None));
            }
            let ts = t.last_heartbeat.as_deref().or(Some(t.updated.as_str()));
            row.push(keyed_text("ix_s", rel_time(ts), Some(Tone::Muted)));
            if include_agent_suffix {
                let ag = short_agent(t.agent.as_deref());
                if !ag.is_empty() {
                    row.push(keyed_text("ix_s", format!("· {ag}"), Some(Tone::Muted)));
                }
            }
            if let Some(ref ag) = t.agent {
                row.push(go_terminal_btn(ag));
            }
        }
        "idl" => {
            row.push(keyed_text("ix_b", "⚠ 미보고 종료", Some(Tone::Bad)));
            row.push(keyed_text("ix_s", "보고 없이 끝났습니다", Some(Tone::Muted)));
            if include_agent_suffix {
                let ag = short_agent(t.agent.as_deref());
                if !ag.is_empty() {
                    row.push(keyed_text("ix_s", format!("· {ag}"), Some(Tone::Muted)));
                }
            }
            row.push(fold_check_btn(iss_id));
        }
        "stl" => {
            row.push(keyed_text(
                "ix_b",
                format!("⚠ 정체 {}분", lv.stale_min),
                Some(Tone::Warn),
            ));
            let safe_summary = if !t.text.trim().is_empty() {
                truncate(t.text.trim(), 44)
            } else {
                t.phase.as_deref().unwrap_or("응답 없음").to_string()
            };
            row.push(keyed_text("ix_s", safe_summary, Some(Tone::Muted)));
            if include_agent_suffix {
                let ag = short_agent(t.agent.as_deref());
                if !ag.is_empty() {
                    row.push(keyed_text("ix_s", format!("· {ag}"), Some(Tone::Muted)));
                }
            }
            if let Some(ref ag) = t.agent {
                row.push(go_terminal_btn(ag));
            }
        }
        _ => {
            let q = find_question(iss_id, t.n, questions);
            row.push(keyed_text("ix_b", "? 답 필요", Some(Tone::Bad)));
            let q_desc = match q {
                Some(q_item) => format!(
                    "Q{} · {} · {} 대기",
                    q_item.id,
                    truncate(q_item.text.trim(), 40),
                    fmt_dur(lv.age_secs)
                ),
                None => format!(
                    "{} · {} 대기",
                    truncate(t.text.trim(), 44),
                    fmt_dur(lv.age_secs)
                ),
            };
            row.push(keyed_text("ix_s", q_desc, Some(Tone::Muted)));
            if include_agent_suffix {
                let ag = short_agent(t.agent.as_deref());
                if !ag.is_empty() {
                    row.push(keyed_text("ix_s", format!("· {ag}"), Some(Tone::Muted)));
                }
            }
            row.push(open_question_btn(q));
        }
    }
    row
}

fn render_collapsed_summary(
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    stale_sec: i64,
) -> Vec<UiNode> {
    let dones = sort_dones_chrono(iss);
    let actives = sort_actives_urgency(iss, alerts);
    if iss.status == "closed" {
        let mut row = vec![
            keyed_text("ix_ok", "☑ 모두 끝남", Some(Tone::Ok)),
            keyed_text(
                "ix_s",
                rel_time(iss.closed.as_deref().or(Some(iss.updated.as_str()))),
                Some(Tone::Muted),
            ),
        ];
        if let Some(last) = dones.last()
            && let Some(first_ev) = evidence_chip_nodes(last, false).into_iter().next()
        {
            row.push(first_ev);
        }
        return vec![UiNode::Stack {
            key: Some("ix_l3:closed".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: row,
        }];
    }

    if actives.len() >= 2 {
        let mut lines: Vec<UiNode> = actives
            .iter()
            .take(3)
            .map(|t| {
                let lv = todo_live_info(t, alerts, stale_sec);
                let k = lv.as_ref().map(|x| x.kind).unwrap_or("act");
                let is_att = k != "act";
                let dot = dot_for(t, lv.as_ref());
                let ag = short_agent(t.agent.as_deref());
                let mut row = vec![keyed_badge(
                    format!("ix_lane_ag:{dot}"),
                    if ag.is_empty() {
                        "담당 없음".to_string()
                    } else {
                        ag
                    },
                    None,
                    true,
                )];
                if is_att && let Some(ref l) = lv {
                    row.extend(attention_line_nodes(t, l, iss.id, questions, false));
                } else {
                    let summary_txt = if !t.text.trim().is_empty() {
                        truncate(t.text.trim(), 54)
                    } else {
                        t.phase.as_deref().unwrap_or("작업 중").to_string()
                    };
                    row.push(keyed_text("ix_s", summary_txt, None));
                    row.push(keyed_text(
                        "ix_s",
                        rel_time(t.last_heartbeat.as_deref().or(Some(t.updated.as_str()))),
                        Some(Tone::Muted),
                    ));
                    if let Some(wt) = worktree_chip(t) {
                        row.push(wt);
                    }
                }
                UiNode::Stack {
                    key: Some(format!("ix_lane:{k}")),
                    dir: "h".to_string(),
                    gap: Some("xs".to_string()),
                    wrap: true,
                    align: Some("center".to_string()),
                    justify: None,
                    pad: None,
                    tone: None,
                    indent: None,
                    children: row,
                }
            })
            .collect();
        if actives.len() > 3 {
            lines.push(keyed_text(
                "ix_lane_more",
                format!("외 {}개 작업 중", actives.len() - 3),
                Some(Tone::Muted),
            ));
        }
        return vec![UiNode::Stack {
            key: Some("ix_lanes".to_string()),
            dir: "v".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: lines,
        }];
    }

    if let Some((Some(t), info)) = issue_attention(iss, alerts, stale_sec) {
        let row = attention_line_nodes(t, &info, iss.id, questions, true);
        return vec![UiNode::Stack {
            key: Some(format!("ix_l3:{}", info.kind)),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: row,
        }];
    }

    if let Some(first) = actives.first() {
        let mut row = Vec::new();
        let summary_txt = if !first.text.trim().is_empty() {
            truncate(first.text.trim(), 58)
        } else {
            first.phase.as_deref().unwrap_or("작업 중").to_string()
        };
        row.push(keyed_text("ix_s", summary_txt, None));
        let ag = short_agent(first.agent.as_deref());
        let tm = rel_time(
            first
                .last_heartbeat
                .as_deref()
                .or(Some(first.updated.as_str())),
        );
        row.push(keyed_text(
            "ix_s",
            if ag.is_empty() {
                tm
            } else {
                format!("{tm} · {ag}")
            },
            Some(Tone::Muted),
        ));
        if let Some(wt) = worktree_chip(first) {
            row.push(wt);
        }
        return vec![UiNode::Stack {
            key: Some("ix_l3:act".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: row,
        }];
    }

    vec![UiNode::Stack {
        key: Some("ix_l3:idle".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: true,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![keyed_text(
            "ix_s",
            "대기 · 작업 중인 TODO 가 없습니다",
            Some(Tone::Muted),
        )],
    }]
}

#[allow(clippy::too_many_arguments)]
fn render_issue_card(
    ctx: &UiContext,
    iss: &IssueTracking,
    meta: &ProjectMeta,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
    group_proj: &str,
    density: &str,
) -> UiNode {
    let att = issue_attention(iss, alerts, stale_sec);
    let open_key = format!("open:{}", iss.id);
    let open = ctx.opt_bool(&open_key).unwrap_or_else(|| {
        if iss.status == "closed" {
            false
        } else if density == "full" {
            true
        } else {
            att.is_some()
        }
    });

    let stages = compute_dynamic_stages(iss, alerts, stale_sec);
    let doing_n = iss.working.iter().filter(|t| t.state == "doing").count();
    let card_kind = if iss.status == "closed" {
        "closed"
    } else if let Some((_, ref info)) = att {
        info.kind
    } else {
        "run"
    };
    let card_tone = if iss.status == "closed" {
        Tone::Muted
    } else if let Some((_, ref info)) = att {
        live_tone(info.kind)
    } else {
        Tone::Default
    };

    let mut header_extra = Vec::new();
    let extra_projs: Vec<&String> = meta
        .projects
        .iter()
        .filter(|p| group_proj.is_empty() || !p.eq_ignore_ascii_case(group_proj))
        .collect();
    if !extra_projs.is_empty() || !meta.loc.is_empty() {
        let mut pj_items: Vec<UiNode> = extra_projs
            .iter()
            .map(|p| UiNode::Badge {
                key: Some("ix_pj_item".to_string()),
                label: (*p).clone(),
                tone: Some(Tone::Default),
                dot: true,
                color: Some(proj_color(p).to_string()),
                mono: false,
            })
            .collect();
        if !meta.loc.is_empty() {
            pj_items.push(keyed_text("ix_pj_loc", meta.loc.clone(), Some(Tone::Muted)));
        }
        header_extra.push(UiNode::Stack {
            key: Some("ix_pj".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: pj_items,
        });
    }
    if doing_n >= 2 {
        header_extra.push(keyed_badge(
            "ix_par",
            format!("병렬 {doing_n}"),
            Some(Tone::Info),
            false,
        ));
    }

    let (stage_badge, stage_tone) = if open {
        (None, None)
    } else if iss.status == "closed" {
        (
            Some(format!("✓ 완료 {}/{}", stages.done_n, stages.total)),
            Some(Tone::Ok),
        )
    } else if let Some(first_cur) = stages.cur.first() {
        let extra = if stages.cur.len() > 1 {
            format!(" 외 {}", stages.cur.len() - 1)
        } else {
            String::new()
        };
        let st = att
            .as_ref()
            .map(|(_, i)| live_tone(i.kind))
            .unwrap_or(Tone::Warn);
        (
            Some(format!(
                "{first_cur}{extra} {}/{}",
                stages.done_n, stages.total
            )),
            Some(st),
        )
    } else {
        let st = att
            .as_ref()
            .map(|(_, i)| live_tone(i.kind))
            .unwrap_or(Tone::Default);
        (
            Some(format!("TODO {}/{}", stages.done_n, stages.total)),
            Some(st),
        )
    };

    let children = if open {
        let mut body = Vec::new();
        if let Some(strip) = render_stage_strip(&stages) {
            body.push(strip);
        }
        body.push(render_timeline(
            ctx, iss, alerts, questions, agents, stale_sec,
        ));
        body
    } else {
        vec![]
    };

    let summary = if open {
        vec![]
    } else {
        render_collapsed_summary(iss, alerts, questions, stale_sec)
    };

    UiNode::Collapsible {
        key: Some(format!("issue:{}:{card_kind}", iss.id)),
        title: iss.title.clone(),
        subtitle: Some(format!("#{}", iss.id)),
        open,
        tone: Some(card_tone),
        badge: stage_badge,
        badge_tone: stage_tone,
        color: Some(status_dot_color(card_kind).to_string()),
        header_extra,
        summary,
        on_toggle: act_set(&open_key, json!(!open)),
        children,
    }
}

pub(crate) async fn build_issues_tab(
    state: &AppState,
    ctx: &UiContext,
    cross: &CrossViewResponse,
) -> Result<UiNode, HubError> {
    let status = ctx.str_val("issue_status", "open");
    let fleet = ctx.str_val("issue_fleet", "all");
    let sort = ctx.str_val("issue_sort", "proj");
    let density = ctx.str_val("issue_density", "compact");
    let default_lay = if ctx.is_wide() { "board" } else { "list" };
    let mut layout = ctx.str_val("issue_layout", default_lay);
    if (layout != "board" && layout != "list") || (layout == "board" && !ctx.is_wide()) {
        layout = "list".to_string();
    }
    let query = ctx.str_val("issue_q", "");
    let q_low = query.trim().to_ascii_lowercase();

    let tr = state.db.get_tracking(Some(&status), None).await?;
    let stale_sec = tr.stale_sec.max(60);
    let all_agents: Vec<&RuntimeAgent> = cross.agents_by_runtime.values().flatten().collect();
    let open_questions = &cross.open_questions;

    let errored_set: HashSet<i64> = tr.errored_todos.iter().map(|a| a.issue_id).collect();
    let stalled_set: HashSet<i64> = tr.stalled_todos.iter().map(|a| a.issue_id).collect();
    let idle_set: HashSet<i64> = tr.unreported_idle_todos.iter().map(|a| a.issue_id).collect();
    let mut alerts_by_issue: HashMap<i64, HashMap<i64, &TrackingAlert>> = HashMap::new();
    for a in tr
        .errored_todos
        .iter()
        .chain(&tr.unreported_idle_todos)
        .chain(&tr.stalled_todos)
    {
        alerts_by_issue
            .entry(a.issue_id)
            .or_default()
            .insert(a.todo_n, a);
    }

    struct Enriched<'a> {
        iss: &'a IssueTracking,
        meta: ProjectMeta,
        bk: &'static str,
        urg: u8,
    }

    let enriched: Vec<Enriched<'_>> = tr
        .issues
        .iter()
        .map(|iss| {
            let meta = infer_project_meta(iss, &all_agents);
            let alerts = alerts_by_issue.get(&iss.id);
            let att = issue_attention(iss, alerts, stale_sec);
            let has_err = errored_set.contains(&iss.id)
                || att.as_ref().is_some_and(|(_, i)| i.kind == "err");
            let bk = if iss.status == "closed" {
                "done"
            } else if att.is_some()
                || has_err
                || stalled_set.contains(&iss.id)
                || idle_set.contains(&iss.id)
            {
                "att"
            } else {
                "run"
            };
            let urg = if iss.status == "closed" {
                20
            } else if let Some((_, ref i)) = att {
                i.urgency
            } else if has_err {
                0
            } else if idle_set.contains(&iss.id) {
                1
            } else if stalled_set.contains(&iss.id) {
                2
            } else {
                9
            };
            Enriched { iss, meta, bk, urg }
        })
        .collect();

    let vis: Vec<&Enriched<'_>> = enriched
        .iter()
        .filter(|e| {
            if q_low.is_empty() {
                return true;
            }
            let mut hay = format!(
                "#{} {} {} {} {} {}",
                e.iss.id,
                e.iss.title,
                e.iss.by.as_deref().unwrap_or(""),
                e.meta.projects.join(" "),
                e.meta.loc,
                e.meta.runtimes.join(" ")
            );
            for t in e.iss.working.iter().chain(&e.iss.remaining).chain(&e.iss.done) {
                hay.push(' ');
                hay.push_str(&t.text);
                if let Some(ref a) = t.agent {
                    hay.push(' ');
                    hay.push_str(a);
                }
                if let Some(ref p) = t.phase {
                    hay.push(' ');
                    hay.push_str(p);
                }
                if let Some(ref sm) = t.summary {
                    hay.push(' ');
                    hay.push_str(sm);
                }
            }
            hay.to_ascii_lowercase().contains(&q_low)
        })
        .collect();

    let cnt_att = vis.iter().filter(|e| e.bk == "att").count();
    let cnt_run = vis.iter().filter(|e| e.bk == "run").count();
    let cnt_done = vis.iter().filter(|e| e.bk == "done").count();

    let shown: Vec<&Enriched<'_>> = vis
        .iter()
        .copied()
        .filter(|e| fleet == "all" || e.bk == fleet)
        .collect();

    // Controls: MOCK-005 v3 — 4-column summary bar + single compact toolbar row
    let seg_btn = |label: &str, pressed: bool, action: super::UiAction| UiNode::Button {
        key: None,
        label: label.to_string(),
        variant: Some("seg".to_string()),
        size: Some("sm".to_string()),
        pressed,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action,
    };

    let fleet_btn = |k: &str, label: &str, n: usize, tone: Option<Tone>| {
        let next = if fleet == k && k != "all" { "all" } else { k };
        UiNode::Button {
            key: Some(format!("fleet:{k}")),
            label: label.to_string(),
            variant: Some("fleet".to_string()),
            size: Some("sm".to_string()),
            pressed: fleet == k,
            disabled: false,
            write_gated: false,
            badge: Some(n.to_string()),
            tone,
            action: act_set("issue_fleet", json!(next)),
        }
    };

    let row1 = UiNode::Grid {
        key: Some("issues_fleet".to_string()),
        columns: 4,
        gap: Some("xs".to_string()),
        min_col_px: None,
        children: vec![
            fleet_btn("all", "전체", vis.len(), None),
            fleet_btn(
                "att",
                if cnt_att > 0 {
                    "확인 필요"
                } else {
                    "✓ 확인 필요"
                },
                cnt_att,
                Some(if cnt_att > 0 { Tone::Bad } else { Tone::Ok }),
            ),
            fleet_btn("run", "진행 중", cnt_run, None),
            fleet_btn("done", "완료", cnt_done, None),
        ],
    };

    let show_closed = status == "all";
    let mut row2_items = vec![
        UiNode::Input {
            key: "issue_q".to_string(),
            label: None,
            value: query.clone(),
            placeholder: Some("이슈 · TODO · 단계 · 에이전트 · 프로젝트 검색…".to_string()),
            input_type: Some("search".to_string()),
            mono: false,
            disabled: false,
            on_change: Some(act_set("issue_q", json!("$value"))),
            on_submit: None,
        },
        UiNode::Select {
            key: "issue_sort".to_string(),
            label: None,
            value: sort.clone(),
            options: vec![
                SelectOption {
                    value: "proj".to_string(),
                    label: "↕ 프로젝트별".to_string(),
                },
                SelectOption {
                    value: "attn".to_string(),
                    label: "↕ 확인 필요 우선".to_string(),
                },
                SelectOption {
                    value: "act".to_string(),
                    label: "↕ 최근 활동".to_string(),
                },
                SelectOption {
                    value: "no".to_string(),
                    label: "↕ 번호 (최신)".to_string(),
                },
            ],
            disabled: false,
            on_change: Some(act_set("issue_sort", json!("$value"))),
        },
        UiNode::Stack {
            key: Some("seg_density".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: vec![
                seg_btn(
                    "간략",
                    density == "compact",
                    act_set_many(&[("issue_density", json!("compact"))], Some("open:")),
                ),
                seg_btn(
                    "자세히",
                    density == "full",
                    act_set_many(&[("issue_density", json!("full"))], Some("open:")),
                ),
            ],
        },
    ];
    if ctx.is_wide() {
        row2_items.push(UiNode::Stack {
            key: Some("seg_layout".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: vec![
                seg_btn(
                    "칸반",
                    layout == "board",
                    act_set("issue_layout", json!("board")),
                ),
                seg_btn(
                    "목록",
                    layout == "list",
                    act_set("issue_layout", json!("list")),
                ),
            ],
        });
    }
    row2_items.push(UiNode::Button {
        key: Some("btn_closed_toggle".to_string()),
        label: "지난 이슈".to_string(),
        variant: Some("chip".to_string()),
        size: Some("sm".to_string()),
        pressed: show_closed,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action: act_set("issue_status", json!(if show_closed { "open" } else { "all" })),
    });
    let row2 = UiNode::Stack {
        key: Some("issues_toolbar".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: true,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: row2_items,
    };

    let cmp_enriched = |mode: &str, a: &&Enriched<'_>, b: &&Enriched<'_>| -> std::cmp::Ordering {
        match mode {
            "no" => b.iss.id.cmp(&a.iss.id),
            "act" => ts_ms(Some(b.iss.updated.as_str())).cmp(&ts_ms(Some(a.iss.updated.as_str()))),
            _ => a.urg.cmp(&b.urg).then_with(|| {
                ts_ms(Some(b.iss.updated.as_str())).cmp(&ts_ms(Some(a.iss.updated.as_str())))
            }),
        }
    };

    let content_node = if vis.is_empty() {
        empty_card(
            "조건에 맞는 이슈가 없습니다",
            Some("검색어를 바꾸거나 지워 보세요."),
            Some(UiNode::Button {
                key: Some("ox_cta:def".to_string()),
                label: "검색 · 거르기 지우기".to_string(),
                variant: Some("default".to_string()),
                size: Some("sm".to_string()),
                pressed: false,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set_many(
                    &[("issue_fleet", json!("all")), ("issue_q", json!(""))],
                    None,
                ),
            }),
        )
    } else if shown.is_empty() {
        let (title, desc) = if fleet == "att" {
            (
                "✓ 지금 확인할 이슈가 없습니다",
                Some(
                    "오류 · 정체 · 답 필요 · 미보고 종료가 생기면 그 프로젝트 묶음 맨 위에 빨강 · 주황 카드로 뜨고, 요약 띠의 수가 늘어납니다.",
                ),
            )
        } else {
            ("이 묶음에 이슈가 없습니다", None)
        };
        empty_card(
            title,
            desc,
            Some(UiNode::Button {
                key: Some("ox_cta:def".to_string()),
                label: "전체 이슈 보기".to_string(),
                variant: Some("default".to_string()),
                size: Some("sm".to_string()),
                pressed: false,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("issue_fleet", json!("all")),
            }),
        )
    } else {
        fn build_proj_groups<'a, 'b>(
            items: &[&'a Enriched<'b>],
            cmp_fn: &dyn Fn(&str, &&Enriched<'b>, &&Enriched<'b>) -> std::cmp::Ordering,
        ) -> Vec<(String, Vec<&'a Enriched<'b>>, u8, i64)> {
            let mut map: BTreeMap<String, Vec<&'a Enriched<'b>>> = BTreeMap::new();
            for &e in items {
                map.entry(e.meta.project.clone()).or_default().push(e);
            }
            let mut out: Vec<(String, Vec<&'a Enriched<'b>>, u8, i64)> = map
                .into_iter()
                .map(|(p, mut list)| {
                    list.sort_by(|a, b| cmp_fn("attn", a, b));
                    let min_u = list.iter().map(|x| x.urg).min().unwrap_or(20);
                    let max_upd = list
                        .iter()
                        .map(|x| ts_ms(Some(x.iss.updated.as_str())))
                        .max()
                        .unwrap_or(0);
                    (p, list, min_u, max_upd)
                })
                .collect();
            out.sort_by(|a, b| {
                a.2.cmp(&b.2)
                    .then_with(|| b.3.cmp(&a.3))
                    .then_with(|| a.0.cmp(&b.0))
            });
            out
        }

        const SECS: &[(&str, &str, Tone)] = &[
            ("att", "확인 필요", Tone::Bad),
            ("run", "진행 중", Tone::Warn),
            ("done", "완료", Tone::Ok),
        ];

        if layout == "board" {
            // D3=1 Web Kanban: single unified .ix-swim 3-column grid (sticky .sh + full-row .lh + 3 .cell)
            let groups = build_proj_groups(&shown, &cmp_enriched);
            let mut swim_children: Vec<UiNode> = SECS
                .iter()
                .map(|&(k, lb, tone)| {
                    let n = shown.iter().filter(|x| x.bk == k).count();
                    UiNode::Card {
                        key: Some(format!("swim_sh:{k}")),
                        title: Some(lb.to_string()),
                        subtitle: None,
                        badge: Some(n.to_string()),
                        badge_tone: Some(tone),
                        tone: Some(tone),
                        header_extra: vec![],
                        children: vec![],
                    }
                })
                .collect();

            for (p, list, _, _) in groups {
                let att_n = list.iter().filter(|x| x.bk == "att").count();
                let mut lane_hdr = vec![
                    UiNode::Badge {
                        key: Some("swim_lh_proj".to_string()),
                        label: p.clone(),
                        tone: Some(Tone::Default),
                        dot: true,
                        color: Some(proj_color(&p).to_string()),
                        mono: false,
                    },
                    keyed_text("ix_gn", format!("{}건", list.len()), Some(Tone::Muted)),
                ];
                if att_n > 0 {
                    lane_hdr.push(keyed_badge(
                        "ix_gc",
                        format!("확인 필요 {att_n}"),
                        Some(Tone::Bad),
                        false,
                    ));
                }
                swim_children.push(UiNode::Stack {
                    key: Some(format!("swim_lh:{p}")),
                    dir: "h".to_string(),
                    gap: Some("xs".to_string()),
                    wrap: true,
                    align: Some("center".to_string()),
                    justify: None,
                    pad: None,
                    tone: None,
                    indent: None,
                    children: lane_hdr,
                });
                for &(k, _, _) in SECS {
                    let cards: Vec<UiNode> = list
                        .iter()
                        .filter(|x| x.bk == k)
                        .map(|x| {
                            render_issue_card(
                                ctx,
                                x.iss,
                                &x.meta,
                                alerts_by_issue.get(&x.iss.id),
                                open_questions,
                                &all_agents,
                                stale_sec,
                                &p,
                                &density,
                            )
                        })
                        .collect();
                    swim_children.push(UiNode::Stack {
                        key: Some(format!("swim_cell:{p}:{k}")),
                        dir: "v".to_string(),
                        gap: Some("sm".to_string()),
                        wrap: false,
                        align: None,
                        justify: None,
                        pad: None,
                        tone: None,
                        indent: None,
                        children: cards,
                    });
                }
            }
            UiNode::Grid {
                key: Some("ix_swim".to_string()),
                columns: 3,
                gap: Some("md".to_string()),
                min_col_px: None,
                children: swim_children,
            }
        } else {
            let wrap_cards = |cards: Vec<UiNode>| -> UiNode {
                UiNode::Grid {
                    key: Some("ix_cards".to_string()),
                    columns: if ctx.is_wide() { 2 } else { 1 },
                    gap: Some("sm".to_string()),
                    min_col_px: None,
                    children: cards,
                }
            };

            if sort == "proj" {
                let groups = build_proj_groups(&shown, &cmp_enriched);
                let nodes: Vec<UiNode> = groups
                    .into_iter()
                    .map(|(p, list, _, _)| {
                        let sec_key = format!("sec:p:{p}");
                        let op = ctx.bool_val(&sec_key, true);
                        let att_n = list.iter().filter(|x| x.bk == "att").count();
                        let cards = if op {
                            vec![wrap_cards(
                                list.iter()
                                    .map(|x| {
                                        render_issue_card(
                                            ctx,
                                            x.iss,
                                            &x.meta,
                                            alerts_by_issue.get(&x.iss.id),
                                            open_questions,
                                            &all_agents,
                                            stale_sec,
                                            &p,
                                            &density,
                                        )
                                    })
                                    .collect(),
                            )]
                        } else {
                            vec![]
                        };
                        let mut hextra = vec![];
                        if att_n > 0 {
                            hextra.push(keyed_badge(
                                "ix_gc",
                                format!("확인 필요 {att_n}"),
                                Some(Tone::Bad),
                                false,
                            ));
                        }
                        UiNode::Collapsible {
                            key: Some(sec_key.clone()),
                            title: p.clone(),
                            subtitle: None,
                            open: op,
                            tone: None,
                            badge: Some(format!("{}건", list.len())),
                            badge_tone: None,
                            color: Some(proj_color(&p).to_string()),
                            header_extra: hextra,
                            summary: vec![],
                            on_toggle: act_set(&sec_key, json!(!op)),
                            children: cards,
                        }
                    })
                    .collect();
                UiNode::Stack {
                    key: Some("ix_list".to_string()),
                    dir: "v".to_string(),
                    gap: Some("md".to_string()),
                    wrap: false,
                    align: None,
                    justify: None,
                    pad: None,
                    tone: None,
                    indent: None,
                    children: nodes,
                }
            } else if sort == "attn" {
                let mut nodes = Vec::new();
                for &(k, lb, tone) in SECS {
                    let mut items: Vec<&Enriched<'_>> =
                        shown.iter().copied().filter(|x| x.bk == k).collect();
                    if items.is_empty() {
                        continue;
                    }
                    items.sort_by(|a, b| cmp_enriched("attn", a, b));
                    let sec_key = format!("sec:s:{k}");
                    let op = ctx.bool_val(&sec_key, true);
                    let cards = if op {
                        vec![wrap_cards(
                            items
                                .iter()
                                .map(|x| {
                                    render_issue_card(
                                        ctx,
                                        x.iss,
                                        &x.meta,
                                        alerts_by_issue.get(&x.iss.id),
                                        open_questions,
                                        &all_agents,
                                        stale_sec,
                                        "",
                                        &density,
                                    )
                                })
                                .collect(),
                        )]
                    } else {
                        vec![]
                    };
                    nodes.push(UiNode::Collapsible {
                        key: Some(sec_key.clone()),
                        title: lb.to_string(),
                        subtitle: if k == "att" {
                            Some("오류 · 정체 · 답 필요".to_string())
                        } else if k == "done" {
                            Some("최근 24시간".to_string())
                        } else {
                            None
                        },
                        open: op,
                        tone: Some(tone),
                        badge: Some(format!("{}건", items.len())),
                        badge_tone: Some(tone),
                        color: None,
                        header_extra: vec![],
                        summary: vec![],
                        on_toggle: act_set(&sec_key, json!(!op)),
                        children: cards,
                    });
                }
                UiNode::Stack {
                    key: Some("ix_list".to_string()),
                    dir: "v".to_string(),
                    gap: Some("md".to_string()),
                    wrap: false,
                    align: None,
                    justify: None,
                    pad: None,
                    tone: None,
                    indent: None,
                    children: nodes,
                }
            } else {
                let mut sorted = shown.clone();
                sorted.sort_by(|a, b| cmp_enriched(&sort, a, b));
                wrap_cards(
                    sorted
                        .iter()
                        .map(|x| {
                            render_issue_card(
                                ctx,
                                x.iss,
                                &x.meta,
                                alerts_by_issue.get(&x.iss.id),
                                open_questions,
                                &all_agents,
                                stale_sec,
                                "",
                                &density,
                            )
                        })
                        .collect(),
                )
            }
        }
    };

    let mut panel_children = vec![row1, row2];
    if !query.trim().is_empty() {
        panel_children.push(keyed_text(
            "ox_hint",
            format!("검색 “{}” — 이슈 {}개", query.trim(), vis.len()),
            Some(Tone::Muted),
        ));
    }
    panel_children.push(content_node);

    Ok(UiNode::Stack {
        key: Some("panel_issues".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: panel_children,
    })
}
