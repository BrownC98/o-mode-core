use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use omode_common::{
    CrossViewResponse, IssueTracking, Question, RuntimeAgent, Todo, TodoLiveness, TrackingAlert,
    TrackingOverview,
};
use serde_json::{Value, json};

use super::{
    SelectOption, Tone, UiContext, UiNode, act_client, act_server, act_set, act_set_many,
    empty_card, pct_encode_query, rel_time, short_agent, short_doc_label, text_node,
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
    /// An open question exists for the issue, so an `ask` stage waits on an answer.
    ask_open: bool,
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
        "closed" | "new" | "past" => "#6fbf8a",
        "err" | "ask" => "#ef7d73",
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

fn agent_who_label(uri: &str, agents: &[&RuntimeAgent]) -> String {
    let short = short_agent(Some(uri));
    if let Some(ag) = find_agent(uri, agents)
        && let Some(role) = super::effective_agent_role(ag)
    {
        return format!("{short} · {}", super::agent_role_kr(role));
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

fn hb_ts(t: &Todo) -> Option<&str> {
    t.last_heartbeat
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(Some(t.updated.as_str()))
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
        "err" | "ask" => Tone::Bad,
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
            "err" => "gone",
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

fn is_unacked_closed(iss: &IssueTracking) -> bool {
    iss.status == "closed"
        && iss
            .acked_at
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
}

pub(crate) fn count_issue_tab_badges(tr: &TrackingOverview) -> (usize, usize) {
    let stale_sec = tr.stale_sec.max(60);
    let errored_set: HashSet<i64> = tr.errored_todos.iter().map(|a| a.issue_id).collect();
    let stalled_set: HashSet<i64> = tr.stalled_todos.iter().map(|a| a.issue_id).collect();
    let mut alerts_by_issue: HashMap<i64, HashMap<i64, &TrackingAlert>> = HashMap::new();
    for a in tr.errored_todos.iter().chain(&tr.stalled_todos) {
        alerts_by_issue
            .entry(a.issue_id)
            .or_default()
            .insert(a.todo_n, a);
    }

    let mut att_cnt = 0usize;
    let mut new_done_cnt = 0usize;
    for iss in &tr.issues {
        if iss.status == "closed" {
            if is_unacked_closed(iss) {
                new_done_cnt += 1;
            }
        } else {
            let alerts = alerts_by_issue.get(&iss.id);
            let att = issue_attention(iss, alerts, stale_sec);
            if att.is_some()
                || errored_set.contains(&iss.id)
                || stalled_set.contains(&iss.id)
            {
                att_cnt += 1;
            }
        }
    }
    (att_cnt, new_done_cnt)
}

fn find_question(iss_id: i64, todo_n: i64, questions: &[Question]) -> Option<&Question> {
    questions
        .iter()
        .find(|q| q.status == "open" && q.issue == Some(iss_id) && q.todo == Some(todo_n))
        .or_else(|| {
            questions
                .iter()
                .find(|q| q.status == "open" && q.issue == Some(iss_id))
        })
}

/// True when the todo waits on a human: ask state, blocked liveness, or ask alert.
fn todo_waits_human(t: &Todo, live: Option<&LiveInfo>) -> bool {
    live.is_some_and(|l| l.kind == "ask")
        || t.state == "ask"
        || t.liveness == Some(TodoLiveness::WaitingHuman)
}

fn has_open_question(iss_id: i64, questions: &[Question]) -> bool {
    questions
        .iter()
        .any(|q| q.status == "open" && q.issue == Some(iss_id))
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

/// Count distinct non-empty agents across active TODOs (canonicalized via `canonical_agent_key`).
fn distinct_active_agent_count(actives: &[&Todo]) -> usize {
    let mut seen: Vec<String> = Vec::new();
    for t in actives {
        let key = crate::db::canonical_agent_key(t.agent.as_deref());
        if !key.is_empty() && !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen.len()
}

/// Ensure each non-empty canonical agent renders at most one active card in a timeline.
/// Priority within the same agent: higher urgency first, then concrete work (steps/phase),
/// then fresher timestamp, then higher `n` (e.g. step #4 beats umbrella #2).
fn collapse_same_agent_actives<'a>(
    actives: &[&'a Todo],
    alerts: Option<&HashMap<i64, &'a TrackingAlert>>,
) -> (Vec<&'a Todo>, Vec<&'a Todo>) {
    let mut ranked: Vec<&'a Todo> = actives.to_vec();
    ranked.sort_by(|a, b| {
        let ua = todo_urgency(a, alerts);
        let ub = todo_urgency(b, alerts);
        let concrete = |t: &Todo| -> u8 {
            let has_steps = t.steps.as_ref().is_some_and(|s| !s.is_empty());
            let has_phase = t.phase.as_deref().is_some_and(|p| !p.trim().is_empty());
            u8::from(has_steps || has_phase)
        };
        ua.cmp(&ub)
            .then_with(|| concrete(b).cmp(&concrete(a)))
            .then_with(|| {
                let da = ts_ms(a.last_heartbeat.as_deref().or(Some(a.updated.as_str())));
                let db = ts_ms(b.last_heartbeat.as_deref().or(Some(b.updated.as_str())));
                db.cmp(&da)
            })
            .then_with(|| b.n.cmp(&a.n))
    });
    let mut seen: HashSet<String> = HashSet::new();
    let mut primary: Vec<&'a Todo> = Vec::new();
    let mut overflow: Vec<&'a Todo> = Vec::new();
    for t in ranked {
        let key = crate::db::canonical_agent_key(t.agent.as_deref());
        if t.state != "doing" || key.is_empty() || seen.insert(key) {
            primary.push(t);
        } else {
            overflow.push(t);
        }
    }
    (primary, overflow)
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

fn compute_dynamic_stages(
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    stale_sec: i64,
) -> DynamicStages {
    let d_list = sort_dones_chrono(iss);
    let a_list = sort_actives_urgency(iss, alerts);
    let t_list = sort_remaining(iss);
    let total = d_list.len() + a_list.len() + t_list.len();
    let att_k = issue_attention(iss, alerts, stale_sec)
        .map(|(_, i)| i.kind)
        .unwrap_or("");
    let ask_open = has_open_question(iss.id, questions);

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
            ask_open,
            done_n: d_list.len(),
            total,
        };
    }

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
        ask_open,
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

fn go_terminal_btn(key: &str, uri: &str) -> UiNode {
    UiNode::Button {
        key: Some(key.to_string()),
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

fn open_question_btn(key: &str, q: &Question) -> UiNode {
    UiNode::Button {
        key: Some(key.to_string()),
        label: format!("질문 열기 · Q{}", q.id),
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
        key: Some("m6_cta:def".to_string()),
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

/// 1-line human result summary for closed issues (D1: NO commit hash or test chips).
fn closed_result_summary(iss: &IssueTracking) -> String {
    let dones = sort_dones_chrono(iss);
    for t in dones.iter().rev() {
        if let Some(ref sm) = t.summary
            && !sm.trim().is_empty()
        {
            return truncate(sm.trim(), 120);
        }
    }
    if let Some(last) = dones.last()
        && !last.text.trim().is_empty()
    {
        return truncate(last.text.trim(), 120);
    }
    "모든 TODO를 끝냈습니다.".to_string()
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
    let is_err =
        live.as_ref().is_some_and(|l| l.kind == "err") || t.liveness == Some(TodoLiveness::Errored);
    let is_ask = todo_waits_human(t, live.as_ref());
    let is_stl = live.as_ref().is_some_and(|l| l.kind == "stl");

    let state_cls = if is_ask { "ask" } else { "doing" };
    let live_mod = if is_err {
        "err"
    } else if is_stl {
        "stl"
    } else {
        ""
    };

    // Open question exists -> user must answer. None -> terminal waits on a permission/block prompt.
    let ask_q = if is_ask {
        find_question(iss_id, t.n, questions)
    } else {
        None
    };
    let (bd_label, tone) = if is_ask {
        (
            if ask_q.is_some() { "? 답 필요" } else { "⚠ 터미널 확인" },
            Tone::Bad,
        )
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

    if state_cls == "doing"
        && live.as_ref().is_some_and(|l| l.kind == "act")
    {
        header_row.push(UiNode::Text {
            key: Some("ox_hb".to_string()),
            text: format!(
                "마지막 소식 {}",
                rel_time(hb_ts(t))
            ),
            variant: Some("body".to_string()),
            tone: Some(Tone::Muted),
            bold: false,
            clamp: None,
            pre: false,
        });
    }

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
            text: t.text.clone(),
            variant: Some("body".to_string()),
            tone: None,
            bold: false,
            clamp: None,
            pre: false,
        },
    ];

    if state_cls == "doing" {
        if is_err || is_stl {
            let ts = hb_ts(t);
            let (tone, title, hint) = if is_err {
                let hint = match todo_error_reason(t) {
                    Some(r) => format!("{r} 단계에서 멈췄습니다."),
                    None => "터미널에서 오류 내용을 확인해 주세요.".to_string(),
                };
                (Tone::Bad, format!("오류로 멈췄습니다 · {}", rel_time(ts)), hint)
            } else {
                let mins = live.as_ref().map_or(1, |l| l.stale_min).max(1);
                (
                    Tone::Warn,
                    format!("{mins}분째 새 소식이 없습니다"),
                    "오래 걸리는 일을 하거나 멈췄을 수 있습니다. 터미널에서 확인해 주세요."
                        .to_string(),
                )
            };
            let mut box_children = vec![
                UiNode::Text {
                    key: Some("ox_lt".to_string()),
                    text: title,
                    variant: Some("body".to_string()),
                    tone: Some(tone),
                    bold: true,
                    clamp: None,
                    pre: false,
                },
                keyed_text("ox_ls", hint, None),
            ];
            if let Some(ref ag) = t.agent {
                box_children.push(go_terminal_btn("ox_cta:pri", ag));
            }
            body.push(UiNode::Stack {
                key: Some("ox_live".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: Some("sm".to_string()),
                tone: Some(tone),
                indent: None,
                children: box_children,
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
            body.push(UiNode::Collapsible {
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
    } else if state_cls == "ask" {
        let q = ask_q;
        let mut lr = Vec::new();
        if let Some(ref lv) = live {
            let pill = if q.is_some() {
                lv.label.clone()
            } else if lv.age_secs > 0 {
                format!("터미널 확인 대기 {}", fmt_dur(lv.age_secs))
            } else {
                "터미널 확인 대기".to_string()
            };
            lr.push(keyed_badge("ox_hp:ask", pill, Some(Tone::Bad), false));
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
        if let Some(q) = q {
            lr.push(open_question_btn("ox_cta:pri", q));
        } else if let Some(ag) = t.agent.as_deref().filter(|s| !s.trim().is_empty()) {
            lr.push(go_terminal_btn("ox_cta:pri", ag));
        }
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
        tone: Some(if is_err || is_ask {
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
        let glyph = if k == "ask" && st.ask_open {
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
    let actives_raw = sort_actives_urgency(iss, alerts);
    let (actives, overflow_actives) = collapse_same_agent_actives(&actives_raw, alerts);
    let mut remaining = sort_remaining(iss);
    if !overflow_actives.is_empty() {
        remaining.extend(overflow_actives);
        remaining.sort_by_key(|t| t.n);
    }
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
        let parallel_agents = distinct_active_agent_count(&actives);
        if parallel_agents >= 2 {
            let (mut doing_n, mut answer_n, mut check_n) = (0, 0, 0);
            for t in &actives {
                let live = todo_live_info(t, alerts, stale_sec);
                if !todo_waits_human(t, live.as_ref()) {
                    doing_n += 1;
                } else if find_question(iss.id, t.n, questions).is_some() {
                    answer_n += 1;
                } else {
                    check_n += 1;
                }
            }
            let mut title = format!("병렬 실행 · {doing_n} 작업 중");
            if answer_n > 0 {
                title.push_str(&format!(" · {answer_n} 답 필요"));
            }
            if check_n > 0 {
                title.push_str(&format!(" · {check_n} 터미널 확인"));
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
                badge: Some(format!("병렬 {parallel_agents}")),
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
                children: std::iter::once(keyed_text("tl_act_hd", "작업 중", Some(Tone::Warn)))
                    .chain(actives.iter().map(|t| {
                        render_todo_card(
                            ctx, t, iss.id, alerts, questions, agents, stale_sec, false,
                        )
                    }))
                    .collect(),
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

/// Concise Korean 1-line reason + single primary CTA for MOCK-006 v3 attention card.
fn render_m6_alert_row(
    iss: &IssueTracking,
    att_todo: Option<&Todo>,
    info: &LiveInfo,
    questions: &[Question],
) -> UiNode {
    let ag_short = att_todo
        .and_then(|t| t.agent.as_deref())
        .map(|a| short_agent(Some(a)))
        .unwrap_or_default();

    let (reason, cta) = match info.kind {
        "ask" => {
            let q = att_todo
                .and_then(|t| find_question(iss.id, t.n, questions))
                .or_else(|| questions.iter().find(|q| q.status == "open" && q.issue == Some(iss.id)));
            match q {
                Some(qi) => {
                    let parts_cnt = qi
                        .parts
                        .as_ref()
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    let txt = if parts_cnt >= 2 {
                        format!("답 기다림 · 결정 {parts_cnt}건")
                    } else if !qi.text.trim().is_empty() {
                        format!("답 기다림 · {}", truncate(qi.text.trim(), 38))
                    } else {
                        format!("답 기다림 · Q{}", qi.id)
                    };
                    (txt, open_question_btn("m6_cta:pri", qi))
                }
                // No open question: the terminal waits for a permission or block, not an answer.
                None => {
                    let txt = if !ag_short.is_empty() {
                        format!("터미널 확인 필요 · {ag_short}")
                    } else {
                        "터미널 확인 필요".to_string()
                    };
                    let btn = att_todo
                        .and_then(|t| t.agent.as_deref())
                        .filter(|s| !s.trim().is_empty())
                        .map(|u| go_terminal_btn("m6_cta:pri", u))
                        .unwrap_or_else(|| fold_check_btn(iss.id));
                    (txt, btn)
                }
            }
        }
        "err" => {
            let txt = if let Some(err) = att_todo.and_then(todo_error_reason) {
                format!("오류로 멈춤 · {}", truncate(&err, 36))
            } else if !ag_short.is_empty() {
                format!("오류로 멈춤 · {ag_short}")
            } else {
                "오류로 멈춤".to_string()
            };
            let btn = att_todo
                .and_then(|t| t.agent.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(|u| go_terminal_btn("m6_cta:pri", u))
                .unwrap_or_else(|| fold_check_btn(iss.id));
            (txt, btn)
        }
        _ => {
            let mins = info.stale_min.max(1);
            let txt = if !ag_short.is_empty() {
                format!("{mins}분째 그대로 · {ag_short}")
            } else {
                format!("{mins}분째 그대로")
            };
            let btn = att_todo
                .and_then(|t| t.agent.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(|u| go_terminal_btn("m6_cta:pri", u))
                .unwrap_or_else(|| fold_check_btn(iss.id));
            (txt, btn)
        }
    };

    UiNode::Stack {
        key: Some("m6_alert".to_string()),
        dir: "h".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: Some("between".to_string()),
        pad: None,
        tone: None,
        indent: None,
        children: vec![keyed_text("m6_alert_txt", reason, None), cta],
    }
}

/// MOCK-006 v3 attention issue card (`m6_ic_att:<id>:<kind>`).
#[allow(clippy::too_many_arguments)]
fn render_m6_att_card(
    ctx: &UiContext,
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
    density: &str,
) -> UiNode {
    let att = issue_attention(iss, alerts, stale_sec);
    let (att_todo, info) = match att {
        Some((t, i)) => (t, i),
        None => (
            iss.working.first(),
            LiveInfo {
                kind: "stl",
                urgency: 2,
                label: "확인 필요".to_string(),
                stale_min: 1,
                age_secs: 60,
            },
        ),
    };
    let open_key = format!("open:{}", iss.id);
    let open = ctx.opt_bool(&open_key).unwrap_or(density == "full");
    let tone = if info.kind == "stl" {
        Tone::Warn
    } else {
        Tone::Bad
    };
    let elapsed = if info.age_secs > 0 {
        fmt_dur(info.age_secs)
    } else {
        rel_time(Some(iss.updated.as_str()))
    };

    let alert_row = render_m6_alert_row(iss, att_todo, &info, questions);
    let stages = compute_dynamic_stages(iss, alerts, questions, stale_sec);
    let children = if open {
        let mut body = vec![alert_row.clone()];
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

    UiNode::Collapsible {
        key: Some(format!("m6_ic_att:{}:{}", iss.id, info.kind)),
        title: iss.title.clone(),
        subtitle: Some(format!("#{}", iss.id)),
        open,
        tone: Some(tone),
        badge: Some(elapsed),
        badge_tone: Some(Tone::Muted),
        color: Some(status_dot_color(info.kind).to_string()),
        header_extra: vec![],
        summary: vec![alert_row],
        on_toggle: act_set(&open_key, json!(!open)),
        children,
    }
}

/// MOCK-006 v3 newly finished unacked card (`m6_nc:<id>`). D1: 1-line summary + [확인], no commit/test chips.
fn render_m6_new_done_card(ctx: &UiContext, iss: &IssueTracking) -> UiNode {
    let summary_txt = closed_result_summary(iss);
    let when = rel_time(iss.closed.as_deref().or(Some(iss.updated.as_str())));

    UiNode::Card {
        key: Some(format!("m6_nc:{}", iss.id)),
        title: Some(iss.title.clone()),
        subtitle: Some(format!("#{}", iss.id)),
        badge: Some(when),
        badge_tone: Some(Tone::Ok),
        tone: Some(Tone::Ok),
        header_extra: vec![],
        children: vec![UiNode::Stack {
            key: Some("m6_nc_r2".to_string()),
            dir: "h".to_string(),
            gap: Some("sm".to_string()),
            wrap: false,
            align: Some("end".to_string()),
            justify: Some("between".to_string()),
            pad: None,
            tone: None,
            indent: None,
            children: vec![
                keyed_text("m6_nc_res", summary_txt, None),
                UiNode::Button {
                    key: Some(format!("m6_ack:{}", iss.id)),
                    label: "확인".to_string(),
                    variant: Some("default".to_string()),
                    size: Some("sm".to_string()),
                    pressed: false,
                    disabled: !ctx.can_write,
                    write_gated: true,
                    badge: None,
                    tone: None,
                    action: act_server("ack_issue", json!({ "id": iss.id }), vec![], None),
                },
            ],
        }],
    }
}

/// MOCK-006 v3 running issue card (`m6_ic_run:<id>`): collapsed 2-line + expandable MOCK-005 v3 timeline.
#[allow(clippy::too_many_arguments)]
fn render_m6_run_card(
    ctx: &UiContext,
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
    density: &str,
) -> UiNode {
    let open_key = format!("open:{}", iss.id);
    let open = ctx.opt_bool(&open_key).unwrap_or(density == "full");
    let stages = compute_dynamic_stages(iss, alerts, questions, stale_sec);
    let actives = sort_actives_urgency(iss, alerts);
    let parallel_agents = distinct_active_agent_count(&actives);

    let mut stage_bits: Vec<String> = Vec::new();
    stage_bits.push(format!("{}/{}", stages.done_n, stages.total));
    if parallel_agents >= 2 {
        stage_bits.push(format!("병렬 {parallel_agents}"));
    } else if let Some(first_phase) = stages.cur.first() {
        stage_bits.push(first_phase.clone());
    } else if let Some(first_t) = actives.first()
        && !first_t.text.trim().is_empty()
    {
        stage_bits.push(truncate(first_t.text.trim(), 24));
    } else {
        stage_bits.push("대기".to_string());
    }
    let mut ag_names: Vec<String> = Vec::new();
    for t in &actives {
        let s = short_agent(t.agent.as_deref());
        if !s.is_empty() && !ag_names.contains(&s) {
            ag_names.push(s);
        }
    }
    if !ag_names.is_empty() {
        stage_bits.push(ag_names.into_iter().take(2).collect::<Vec<_>>().join(", "));
    }
    let stg_line = stage_bits.join(" · ");

    let when = rel_time(Some(iss.updated.as_str()));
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

    UiNode::Collapsible {
        key: Some(format!("m6_ic_run:{}", iss.id)),
        title: iss.title.clone(),
        subtitle: Some(format!("#{}", iss.id)),
        open,
        tone: Some(Tone::Default),
        badge: Some(when),
        badge_tone: Some(Tone::Muted),
        color: Some(status_dot_color("run").to_string()),
        header_extra: vec![],
        summary: vec![keyed_text("m6_stg", stg_line, Some(Tone::Muted))],
        on_toggle: act_set(&open_key, json!(!open)),
        children,
    }
}

/// MOCK-006 v3 past acked issue card (`m6_ic_past:<id>`).
#[allow(clippy::too_many_arguments)]
fn render_m6_past_card(
    ctx: &UiContext,
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    questions: &[Question],
    agents: &[&RuntimeAgent],
    stale_sec: i64,
) -> UiNode {
    let open_key = format!("open:{}", iss.id);
    let open = ctx.opt_bool(&open_key).unwrap_or(false);
    let summary_txt = closed_result_summary(iss);
    let when = rel_time(iss.closed.as_deref().or(Some(iss.updated.as_str())));

    let children = if open {
        vec![render_timeline(
            ctx, iss, alerts, questions, agents, stale_sec,
        )]
    } else {
        vec![]
    };

    UiNode::Collapsible {
        key: Some(format!("m6_ic_past:{}", iss.id)),
        title: iss.title.clone(),
        subtitle: Some(format!("#{}", iss.id)),
        open,
        tone: Some(Tone::Muted),
        badge: Some(when),
        badge_tone: Some(Tone::Muted),
        color: Some(status_dot_color("past").to_string()),
        header_extra: vec![],
        summary: vec![keyed_text("m6_stg", summary_txt, Some(Tone::Muted))],
        on_toggle: act_set(&open_key, json!(!open)),
        children,
    }
}

/// Wide Kanban board card (preserved for wide viewport when issue_layout == "board").
#[allow(clippy::too_many_arguments)]
fn render_wide_kanban_card(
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

    let stages = compute_dynamic_stages(iss, alerts, questions, stale_sec);
    let parallel_agents = {
        let doing: Vec<&Todo> = iss.working.iter().filter(|t| t.state == "doing").collect();
        distinct_active_agent_count(&doing)
    };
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
    if parallel_agents >= 2 {
        header_extra.push(keyed_badge(
            "ix_par",
            format!("병렬 {parallel_agents}"),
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
    } else if let Some((att_t, ref info)) = att {
        vec![render_m6_alert_row(iss, att_t, info, questions)]
    } else if iss.status == "closed" {
        vec![keyed_text(
            "m6_stg",
            closed_result_summary(iss),
            Some(Tone::Muted),
        )]
    } else {
        vec![keyed_text(
            "m6_stg",
            format!("{}/{}", stages.done_n, stages.total),
            Some(Tone::Muted),
        )]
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

pub(crate) fn build_issues_tab(
    ctx: &UiContext,
    cross: &CrossViewResponse,
    tr: &TrackingOverview,
    all_questions: &[Question],
) -> UiNode {
    // Legacy `new` fleet (MOCK-006 pulse button) is gone; unknown values behave like `all`.
    let fleet = match ctx.str_val("issue_fleet", "all").as_str() {
        f @ ("att" | "run" | "done") => f.to_string(),
        _ => "all".to_string(),
    };
    let sort = ctx.str_val("issue_sort", "no");
    let density = ctx.str_val("issue_density", "compact");
    let show_past = ctx.bool_val("issue_past", false) || ctx.str_val("issue_status", "") == "all";
    let query = ctx.str_val("issue_q", "");
    let q_low = query.trim().to_ascii_lowercase();
    let drawer_open = ctx.bool_val("issue_drawer", false) || !q_low.is_empty();

    let default_lay = if ctx.is_wide() { "board" } else { "list" };
    let mut layout = ctx.str_val("issue_layout", default_lay);
    if (layout != "board" && layout != "list") || (layout == "board" && !ctx.is_wide()) {
        layout = "list".to_string();
    }

    let stale_sec = tr.stale_sec.max(60);
    let all_agents: Vec<&RuntimeAgent> = cross.agents_by_runtime.values().flatten().collect();

    let errored_set: HashSet<i64> = tr.errored_todos.iter().map(|a| a.issue_id).collect();
    let stalled_set: HashSet<i64> = tr.stalled_todos.iter().map(|a| a.issue_id).collect();
    let mut alerts_by_issue: HashMap<i64, HashMap<i64, &TrackingAlert>> = HashMap::new();
    for a in tr.errored_todos.iter().chain(&tr.stalled_todos) {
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
                if is_unacked_closed(iss) { "new" } else { "past" }
            } else if att.is_some()
                || has_err
                || stalled_set.contains(&iss.id)
            {
                "att"
            } else {
                "run"
            };
            let urg = if iss.status == "closed" {
                if bk == "new" { 10 } else { 20 }
            } else if let Some((_, ref i)) = att {
                i.urgency
            } else if has_err {
                0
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
    let cnt_past = vis.iter().filter(|e| e.bk == "past").count();

    // 1. MOCK-006 v3 1-row 30px pulse bar
    let pulse_btn = |k: &str, label: &str, n: usize, tone: Tone| {
        let next = if fleet == k { "all" } else { k };
        UiNode::Button {
            key: Some(format!("m6_pf:{k}")),
            label: label.to_string(),
            variant: Some("pill".to_string()),
            size: Some("sm".to_string()),
            pressed: fleet == k,
            disabled: false,
            write_gated: false,
            badge: Some(n.to_string()),
            tone: Some(tone),
            action: act_set("issue_fleet", json!(next)),
        }
    };

    let mut pulse_items = vec![
        pulse_btn("att", "확인", cnt_att, Tone::Bad),
        pulse_btn("run", "진행", cnt_run, Tone::Warn),
    ];
    pulse_items.push(UiNode::Button {
        key: Some("m6_drawer_btn".to_string()),
        label: "⌕".to_string(),
        variant: Some("ghost".to_string()),
        size: Some("sm".to_string()),
        pressed: drawer_open,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action: act_set("issue_drawer", json!(!drawer_open)),
    });

    let pulse_bar = UiNode::Stack {
        key: Some("m6_pulse".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: pulse_items,
    };

    let mut panel_children = vec![pulse_bar];

    // 1b. MOCK-010 "방금 끝남" inbox: 1-line button, inline list only while open.
    let mut new_list: Vec<&Enriched<'_>> = vis.iter().copied().filter(|e| e.bk == "new").collect();
    new_list.sort_by_key(|a| std::cmp::Reverse(a.iss.id));
    if !new_list.is_empty() {
        let inbox_open = ctx.bool_val("issue_inbox_open", false);
        panel_children.push(UiNode::Button {
            key: Some("m6_inbox".to_string()),
            label: format!(
                "방금 끝남 · {}건 확인 {}",
                new_list.len(),
                if inbox_open { "▾" } else { "▸" }
            ),
            variant: Some("default".to_string()),
            size: Some("sm".to_string()),
            pressed: inbox_open,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: Some(Tone::Info),
            action: act_set("issue_inbox_open", json!(!inbox_open)),
        });
        if inbox_open {
            let new_ids: Vec<i64> = new_list.iter().map(|e| e.iss.id).collect();
            let mut items = vec![UiNode::Stack {
                key: Some("m6_inbox_hd".to_string()),
                dir: "h".to_string(),
                gap: Some("sm".to_string()),
                wrap: false,
                align: Some("center".to_string()),
                justify: Some("between".to_string()),
                pad: None,
                tone: None,
                indent: None,
                children: vec![
                    keyed_text(
                        "m6_sh:new",
                        format!("방금 끝남 {}건 · 번호순", new_list.len()),
                        Some(Tone::Info),
                    ),
                    UiNode::Button {
                        key: Some("m6_ack_all".to_string()),
                        label: "모두 확인".to_string(),
                        variant: Some("default".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: !ctx.can_write,
                        write_gated: true,
                        badge: None,
                        tone: None,
                        action: act_server("ack_issue", json!({ "ids": new_ids }), vec![], None),
                    },
                ],
            }];
            items.extend(new_list.iter().map(|e| render_m6_new_done_card(ctx, e.iss)));
            panel_children.push(UiNode::Stack {
                key: Some("m6_grp:new".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: items,
            });
        }
    }

    // 2. Collapsible ⌕ drawer (search, sort, past issues toggle, wide layout toggle)
    if drawer_open {
        let mut drawer_items = vec![
            UiNode::Input {
                key: "issue_q".to_string(),
                label: None,
                value: query.clone(),
                placeholder: Some("번호 · 제목 · 에이전트".to_string()),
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
                        value: "no".to_string(),
                        label: "번호 순".to_string(),
                    },
                    SelectOption {
                        value: "urg".to_string(),
                        label: "급한 순".to_string(),
                    },
                    SelectOption {
                        value: "act".to_string(),
                        label: "최근 순".to_string(),
                    },
                    SelectOption {
                        value: "proj".to_string(),
                        label: "프로젝트별".to_string(),
                    },
                ],
                disabled: false,
                on_change: Some(act_set("issue_sort", json!("$value"))),
            },
        ];
        if ctx.is_wide() {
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
            drawer_items.push(UiNode::Stack {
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
        drawer_items.push(UiNode::Button {
            key: Some("btn_closed_toggle".to_string()),
            label: format!("지난 이슈 {cnt_past}"),
            variant: Some("chip".to_string()),
            size: Some("sm".to_string()),
            pressed: show_past,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: None,
            action: act_set_many(
                &[
                    ("issue_past", json!(!show_past)),
                    (
                        "issue_status",
                        json!(if !show_past { "all" } else { "open" }),
                    ),
                ],
                None,
            ),
        });
        panel_children.push(UiNode::Stack {
            key: Some("m6_drawer".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: Some("sm".to_string()),
            tone: None,
            indent: None,
            children: drawer_items,
        });
    }

    let cmp_enriched = |mode: &str, a: &&Enriched<'_>, b: &&Enriched<'_>| -> std::cmp::Ordering {
        match mode {
            "act" => ts_ms(Some(b.iss.updated.as_str()))
                .cmp(&ts_ms(Some(a.iss.updated.as_str())))
                .then_with(|| b.iss.id.cmp(&a.iss.id)),
            "urg" => a.urg.cmp(&b.urg).then_with(|| b.iss.id.cmp(&a.iss.id)),
            // "no" (default) and "proj": issue number descending
            _ => b.iss.id.cmp(&a.iss.id),
        }
    };

    // 3. Body: wide Kanban (`ix_swim`) OR MOCK-006 v3 vertical sections (`att -> new -> run -> past`)
    let content_node = if layout == "board" {
        let board_items: Vec<&Enriched<'_>> = vis
            .iter()
            .copied()
            .filter(|e| {
                if e.bk == "new" {
                    return false;
                }
                if fleet != "all" {
                    return e.bk == fleet || (fleet == "done" && e.bk == "past");
                }
                e.bk != "past" || show_past || !q_low.is_empty()
            })
            .collect();

        if board_items.is_empty() {
            empty_card("표시할 이슈가 없습니다.", None, None)
        } else {
            let mut map: BTreeMap<String, Vec<&Enriched<'_>>> = BTreeMap::new();
            for &e in &board_items {
                map.entry(e.meta.project.clone()).or_default().push(e);
            }
            let mut groups: Vec<(String, Vec<&Enriched<'_>>, i64)> = map
                .into_iter()
                .map(|(p, mut list)| {
                    list.sort_by(|a, b| cmp_enriched(&sort, a, b));
                    let max_id = list.iter().map(|x| x.iss.id).max().unwrap_or(0);
                    (p, list, max_id)
                })
                .collect();
            groups.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

            const SECS: &[(&str, &str, Tone)] = &[
                ("att", "확인 필요", Tone::Bad),
                ("run", "진행 중", Tone::Warn),
                ("done", "완료", Tone::Ok),
            ];
            let mut swim_children: Vec<UiNode> = SECS
                .iter()
                .map(|&(k, lb, tone)| {
                    let n = board_items
                        .iter()
                        .filter(|x| {
                            if k == "done" {
                                x.bk == "past"
                            } else {
                                x.bk == k
                            }
                        })
                        .count();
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

            for (p, list, _) in groups {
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
                        .filter(|x| {
                            if k == "done" {
                                x.bk == "past"
                            } else {
                                x.bk == k
                            }
                        })
                        .map(|x| {
                            render_wide_kanban_card(
                                ctx,
                                x.iss,
                                &x.meta,
                                alerts_by_issue.get(&x.iss.id),
                                all_questions,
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
        }
    } else {
        // Section order: 확인 필요 -> 진행 -> 지난 이슈 (방금 끝남 lives in the `m6_inbox` button above)
        let mut att_list: Vec<&Enriched<'_>> = vis.iter().copied().filter(|e| e.bk == "att").collect();
        let mut run_list: Vec<&Enriched<'_>> = vis.iter().copied().filter(|e| e.bk == "run").collect();
        let mut past_list: Vec<&Enriched<'_>> = vis.iter().copied().filter(|e| e.bk == "past").collect();

        att_list.sort_by(|a, b| cmp_enriched(&sort, a, b));
        run_list.sort_by(|a, b| cmp_enriched(&sort, a, b));
        past_list.sort_by_key(|a| std::cmp::Reverse(a.iss.id));

        let mut sections: Vec<UiNode> = Vec::new();

        // Section 1: 확인 필요
        if (fleet == "all" || fleet == "att") && !att_list.is_empty() {
            let mut items = vec![keyed_text(
                "m6_sh:att",
                format!("확인 필요 {}", att_list.len()),
                Some(Tone::Bad),
            )];
            for e in &att_list {
                items.push(render_m6_att_card(
                    ctx,
                    e.iss,
                    alerts_by_issue.get(&e.iss.id),
                    all_questions,
                    &all_agents,
                    stale_sec,
                    &density,
                ));
            }
            sections.push(UiNode::Stack {
                key: Some("m6_grp:att".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: items,
            });
        }

        // Section 2: 진행 (grouped by project when sort is urg/proj)
        if (fleet == "all" || fleet == "run") && !run_list.is_empty() {
            let mut items = vec![keyed_text(
                "m6_sh:run",
                format!("진행 {}", run_list.len()),
                Some(Tone::Warn),
            )];
            if sort == "urg" || sort == "proj" {
                let mut by_proj: BTreeMap<String, Vec<&Enriched<'_>>> = BTreeMap::new();
                for e in &run_list {
                    by_proj.entry(e.meta.project.clone()).or_default().push(e);
                }
                let mut p_groups: Vec<(String, Vec<&Enriched<'_>>, i64)> = by_proj
                    .into_iter()
                    .map(|(p, list)| {
                        let max_id = list.iter().map(|x| x.iss.id).max().unwrap_or(0);
                        (p, list, max_id)
                    })
                    .collect();
                p_groups.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

                for (p, list, _) in p_groups {
                    items.push(keyed_text("m6_proj", p, Some(Tone::Muted)));
                    for e in list {
                        items.push(render_m6_run_card(
                            ctx,
                            e.iss,
                            alerts_by_issue.get(&e.iss.id),
                            all_questions,
                            &all_agents,
                            stale_sec,
                            &density,
                        ));
                    }
                }
            } else {
                for e in &run_list {
                    items.push(render_m6_run_card(
                        ctx,
                        e.iss,
                        alerts_by_issue.get(&e.iss.id),
                        all_questions,
                        &all_agents,
                        stale_sec,
                        &density,
                    ));
                }
            }
            sections.push(UiNode::Stack {
                key: Some("m6_grp:run".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: items,
            });
        }

        // Section 4: 지난 이슈 (only when toggled on or search matches past)
        if fleet == "all" && (show_past || !q_low.is_empty()) && !past_list.is_empty() {
            let mut items = vec![keyed_text(
                "m6_sh:past",
                format!("지난 이슈 {}", past_list.len()),
                Some(Tone::Muted),
            )];
            for e in past_list.iter().take(40) {
                items.push(render_m6_past_card(
                    ctx,
                    e.iss,
                    alerts_by_issue.get(&e.iss.id),
                    all_questions,
                    &all_agents,
                    stale_sec,
                ));
            }
            sections.push(UiNode::Stack {
                key: Some("m6_grp:past".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: items,
            });
        }

        if sections.is_empty() {
            if !q_low.is_empty() {
                empty_card(
                    "조건에 맞는 이슈가 없습니다.",
                    Some("검색어를 바꾸거나 지워 보세요."),
                    Some(UiNode::Button {
                        key: Some("m6_cta:def".to_string()),
                        label: "검색 지우기".to_string(),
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
            } else if fleet == "att" {
                empty_card(
                    "확인할 이슈가 없습니다.",
                    Some("오류 · 정체 · 답 필요가 생기면 여기에 바로 뜹니다."),
                    Some(UiNode::Button {
                        key: Some("m6_cta:def".to_string()),
                        label: "전체 보기".to_string(),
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
                empty_card("진행 중인 이슈가 없습니다.", None, None)
            }
        } else {
            UiNode::Stack {
                key: Some("m6_list".to_string()),
                dir: "v".to_string(),
                gap: Some("sm".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: sections,
            }
        }
    };

    panel_children.push(content_node);

    UiNode::Stack {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omode_common::TodoStep;

    fn mk_todo(n: i64, agent: Option<&str>, text: &str, with_step: bool) -> Todo {
        Todo {
            n,
            text: text.to_string(),
            agent: agent.map(str::to_string),
            state: "doing".to_string(),
            updated: "2026-12-09T05:00:00Z".to_string(),
            qid: None,
            dropped: None,
            from: None,
            from_state: None,
            phase: None,
            progress_note: None,
            steps: with_step.then(|| {
                vec![TodoStep {
                    id: "s1".to_string(),
                    text: "Step 1".to_string(),
                    done: false,
                    at: "2026-12-09T05:00:00Z".to_string(),
                }]
            }),
            summary: None,
            evidence: None,
            last_heartbeat: Some("2026-12-09T05:00:00Z".to_string()),
            liveness: Some(TodoLiveness::Active),
            extra: Default::default(),
        }
    }

    #[test]
    fn collapse_same_agent_actives_keeps_single_concrete_card_per_agent() {
        let umbrella = mk_todo(2, Some("herdr://wsl/t16j"), "Umbrella", false);
        let step_work = mk_todo(4, Some("WSL/T16J"), "Concrete step", true);
        let other = mk_todo(5, Some("herdr://wsl/t16k"), "Other agent", false);
        let unassigned_a = mk_todo(6, None, "Unassigned A", false);
        let unassigned_b = mk_todo(7, None, "Unassigned B", false);

        let all = vec![&umbrella, &step_work, &other, &unassigned_a, &unassigned_b];
        let (primary, overflow) = collapse_same_agent_actives(&all, None);
        let primary_ns: Vec<i64> = primary.iter().map(|t| t.n).collect();
        let overflow_ns: Vec<i64> = overflow.iter().map(|t| t.n).collect();

        assert!(primary_ns.contains(&4), "concrete step #4 wins: {primary_ns:?}");
        assert!(primary_ns.contains(&5), "other agent #5 stays: {primary_ns:?}");
        assert!(primary_ns.contains(&6) && primary_ns.contains(&7), "unassigned stay: {primary_ns:?}");
        assert_eq!(overflow_ns, vec![2], "umbrella #2 moves to overflow");
    }
}
