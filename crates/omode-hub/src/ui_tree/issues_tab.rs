use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::DateTime;
use omode_common::{CrossViewResponse, IssueTracking, RuntimeAgent, Todo, TodoLiveness, TrackingAlert};
use serde_json::{Value, json};

use crate::db::HubError;
use crate::server::AppState;

use super::{
    SelectOption, Tone, UiContext, UiNode, act_client, act_set, act_set_many, badge_node,
    empty_card, hstack, pct_encode_query, rel_time, short_agent, text_node, vstack,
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
        "o-mode-core" => "#3b8c96",
        "Herdr" | "o-mode" => "#a4581a",
        "Paseo" => "#7c56a8",
        "Loom" => "#3a7a5c",
        "Orca" => "#2a5f96",
        "기타" => "#6b7079",
        _ => {
            const PAL: &[&str] = &[
                "#2a5f96", "#3b8c96", "#7c56a8", "#3a7a5c", "#a4581a", "#8c5a2b", "#4d6b9a",
                "#6d5c96",
            ];
            let mut h: i32 = 0;
            for b in name.bytes() {
                h = h.wrapping_shl(5).wrapping_sub(h).wrapping_add(b as i32);
            }
            PAL[h.unsigned_abs() as usize % PAL.len()]
        }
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
    if let Some(first) = t.split(|c: char| c.is_whitespace() || c == ':' || c == '/').next()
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
            "API" | "PDF" | "SQL" | "HTTP" | "SSE" | "JSON" | "HTML" | "CSS" | "UI" | "UX"
                | "CLI" | "MCP" | "WSL" | "WIN" | "E2E" | "MOCK" | "DEC" | "RPT" | "FIX" | "ADD"
                | "TEST" | "WIP" | "TODO" | "BUG" | "FEAT"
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
        if !p.is_empty() && !proj_list.contains(&p) {
            proj_list.push(p);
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
        if let Some(ag) = agents.iter().find(|a| {
            a.uri == *u
                || a.address.as_deref() == Some(u.as_str())
                || a.address
                    .as_deref()
                    .is_some_and(|addr| format!("herdr://{addr}") == *u)
        }) {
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
    if t.state == "ask" || t.liveness == Some(TodoLiveness::WaitingHuman) {
        return 1;
    }
    if t.liveness == Some(TodoLiveness::UnreportedIdle)
        || al.is_some_and(|a| a.kind == "unreported_idle")
    {
        return 2;
    }
    if t.liveness == Some(TodoLiveness::Stalled) || al.is_some_and(|a| a.kind == "stalled") {
        return 3;
    }
    9
}

fn todo_live_info(t: &Todo, alerts: Option<&HashMap<i64, &TrackingAlert>>) -> Option<LiveInfo> {
    let r = todo_urgency(t, alerts);
    let ts = t.last_heartbeat.as_deref().or(Some(t.updated.as_str()));
    match r {
        0 => Some(LiveInfo {
            kind: "err",
            urgency: 0,
            label: format!("⚠ 오류 · {}", rel_time(ts)),
        }),
        1 => Some(LiveInfo {
            kind: "ask",
            urgency: 1,
            label: format!("? 답 기다림 · {}", rel_time(ts)),
        }),
        2 => Some(LiveInfo {
            kind: "idl",
            urgency: 2,
            label: "⚠ 미보고 종료".to_string(),
        }),
        3 => Some(LiveInfo {
            kind: "stl",
            urgency: 3,
            label: format!("⚠ 정체 · {}", rel_time(ts)),
        }),
        _ if t.state == "doing" => Some(LiveInfo {
            kind: "act",
            urgency: 9,
            label: format!("● 실행 중 · {}", rel_time(ts)),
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

fn liveness_label(l: TodoLiveness) -> (&'static str, Tone) {
    match l {
        TodoLiveness::Active => ("실행 중", Tone::Ok),
        TodoLiveness::Errored => ("오류", Tone::Bad),
        TodoLiveness::Stalled => ("지연", Tone::Warn),
        TodoLiveness::UnreportedIdle => ("미보고 유휴", Tone::Bad),
        TodoLiveness::WaitingHuman => ("확인 필요", Tone::Bad),
        TodoLiveness::Queued => ("대기", Tone::Default),
        TodoLiveness::Completed => ("완료", Tone::Ok),
    }
}

fn issue_attention<'a>(
    iss: &'a IssueTracking,
    alerts: Option<&HashMap<i64, &'a TrackingAlert>>,
) -> Option<(Option<&'a Todo>, LiveInfo)> {
    if iss.status == "closed" {
        return None;
    }
    let mut best: Option<(Option<&Todo>, LiveInfo)> = None;
    for t in &iss.working {
        if let Some(info) = todo_live_info(t, alerts)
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
                urgency: 1,
                label: "? 답 기다림".to_string(),
            },
        ));
    }
    best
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
            ts_ms(Some(t.updated.as_str()).filter(|s| !s.is_empty()).or(t.last_heartbeat.as_deref())),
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
) -> DynamicStages {
    let d_list = sort_dones_chrono(iss);
    let a_list = sort_actives_urgency(iss, alerts);
    let t_list = sort_remaining(iss);
    let total = d_list.len() + a_list.len() + t_list.len();
    let att_k = issue_attention(iss, alerts).map(|(_, i)| i.kind).unwrap_or("");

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

fn last_tool_text(t: &Todo) -> Option<String> {
    if let Some(ref ev) = t.evidence
        && let Some(lt) = ev.extra.get("last_tool")
    {
        if let Some(obj) = lt.as_object() {
            let nm = obj.get("name").and_then(Value::as_str).unwrap_or("");
            let tg = obj.get("target").and_then(Value::as_str).unwrap_or("");
            let s = format!("{nm} {tg}").trim().to_string();
            if !s.is_empty() {
                return Some(truncate(&s, 72));
            }
        } else if let Some(s) = lt.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(truncate(s, 72));
        }
    }
    t.progress_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate(s, 84))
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
        Some(badge_node(label, Some(Tone::Muted), true))
    }
}

fn evidence_chips(t: &Todo) -> Option<UiNode> {
    let ev = t.evidence.as_ref()?;
    let mut chips: Vec<UiNode> = Vec::new();
    if let Some(ref c) = ev.commit {
        chips.push(badge_node(
            format!("commit {}", truncate(c, 9)),
            None,
            true,
        ));
    }
    if let Some(ref tests) = ev.tests {
        let low = tests.to_ascii_lowercase();
        let ok = low.contains("pass") || low.contains("ok") || tests.contains("통과") || low.contains("0 failed");
        chips.push(badge_node(
            truncate(tests, 68),
            if ok { Some(Tone::Ok) } else { None },
            true,
        ));
    }
    if let Some(ref br) = ev.branch
        && br != "main"
    {
        chips.push(badge_node(format!("branch:{br}"), None, true));
    }
    if let Some(fc) = ev.files_changed
        && fc > 0
    {
        chips.push(badge_node(format!("files:+{fc}"), None, true));
    }
    if let Some(doc) = ev.extra.get("doc").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        chips.push(UiNode::Button {
            key: None,
            label: doc.to_string(),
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
                    "doc_id": doc
                }),
            ),
        });
    }
    if let Some(ref url) = ev.url {
        chips.push(badge_node(truncate(url, 48), Some(Tone::Info), true));
    }
    if let Some(err) = todo_error_reason(t) {
        chips.push(badge_node(format!("error:{}", truncate(&err, 60)), Some(Tone::Bad), true));
    }
    if chips.is_empty() {
        None
    } else {
        Some(hstack("xs", true, chips))
    }
}

fn focus_agent_button(uri: &str, tone: Tone) -> UiNode {
    UiNode::Button {
        key: None,
        label: short_agent(Some(uri)),
        variant: Some("chip".to_string()),
        size: Some("sm".to_string()),
        pressed: false,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: Some(tone),
        action: act_client("focus_agent", json!({ "uri": uri })),
    }
}

fn render_todo_card(
    ctx: &UiContext,
    t: &Todo,
    bucket: &str,
    iss_id: i64,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    is_parallel: bool,
    title_prefix: Option<&str>,
) -> UiNode {
    let live = todo_live_info(t, alerts);
    let al = alerts.and_then(|m| m.get(&t.n)).copied();
    let is_err = live.as_ref().is_some_and(|l| l.kind == "err") || t.liveness == Some(TodoLiveness::Errored);
    let is_ask = live.as_ref().is_some_and(|l| l.kind == "ask")
        || t.state == "ask"
        || t.liveness == Some(TodoLiveness::WaitingHuman);
    let is_idl = live.as_ref().is_some_and(|l| l.kind == "idl");
    let is_stl = live.as_ref().is_some_and(|l| l.kind == "stl");

    let (bd_label, tone) = if bucket == "done" {
        ("☑ 완료", Tone::Ok)
    } else if is_err {
        ("✕ 오류", Tone::Bad)
    } else if is_ask {
        ("? 답 필요", Tone::Bad)
    } else if is_idl {
        ("⚠ 미보고", Tone::Bad)
    } else if is_stl {
        ("⚠ 정체", Tone::Warn)
    } else if bucket == "working" {
        ("◐ 작업 중", Tone::Warn)
    } else {
        ("☐ 아직 안 함", Tone::Muted)
    };

    let mut header_row = vec![
        badge_node(bd_label, Some(tone), false),
        badge_node(format!("#{}", t.n), Some(Tone::Muted), true),
    ];
    if is_parallel && let Some(ref ph) = t.phase {
        header_row.push(badge_node(ph.clone(), Some(Tone::Accent), false));
    }
    if let Some(ref ag) = t.agent {
        header_row.push(focus_agent_button(ag, tone));
    } else {
        header_row.push(text_node("담당 없음", Some("muted"), Some(Tone::Muted)));
    }
    if bucket == "working" && let Some(liv) = t.liveness {
        let (ll, lt) = liveness_label(liv);
        header_row.push(badge_node(ll, Some(lt), false));
    }
    header_row.push(text_node(
        rel_time(t.last_heartbeat.as_deref().or(Some(t.updated.as_str()))),
        Some("muted"),
        Some(Tone::Muted),
    ));

    let full_text = match title_prefix {
        Some(p) => format!("{p} {}", t.text),
        None => t.text.clone(),
    };
    let text_key = format!("full:{iss_id}:{}", t.n);
    let is_long = full_text.chars().count() > 92;
    let is_full = ctx.bool_val(&text_key, false);

    let mut body = vec![
        hstack("xs", true, header_row),
        UiNode::Text {
            key: None,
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
            key: None,
            label: if is_full { "접기" } else { "전체 보기" }.to_string(),
            variant: Some("link".to_string()),
            size: Some("sm".to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: Some(Tone::Accent),
            action: act_set(&text_key, json!(!is_full)),
        });
    }

    if bucket == "working" {
        let mut live_children = Vec::new();
        let mut lr = Vec::new();
        if let Some(ref lv) = live {
            lr.push(badge_node(lv.label.clone(), Some(live_tone(lv.kind)), false));
        }
        if let Some(tool) = last_tool_text(t) {
            lr.push(text_node(tool, Some("code"), Some(Tone::Info)));
        }
        if let Some(wt) = worktree_chip(t) {
            lr.push(wt);
        }
        if !lr.is_empty() {
            live_children.push(hstack("xs", true, lr));
        }
        let warn_reason = todo_error_reason(t).or_else(|| al.map(|a| a.reason.clone()));
        if is_err && let Some(ref r) = warn_reason {
            live_children.push(text_node(format!("오류: {r}"), Some("body"), Some(Tone::Bad)));
        } else if is_idl {
            live_children.push(text_node(
                warn_reason.unwrap_or_else(|| "보고 없이 종료되었습니다.".to_string()),
                Some("body"),
                Some(Tone::Bad),
            ));
        } else if is_stl {
            live_children.push(text_node(
                warn_reason.unwrap_or_else(|| "오랫동안 새 소식이 없습니다.".to_string()),
                Some("body"),
                Some(Tone::Warn),
            ));
        }
        if let Some(ref steps) = t.steps
            && !steps.is_empty()
        {
            let done_n = steps.iter().filter(|s| s.done).count();
            let step_key = format!("step:{iss_id}:{}", t.n);
            let step_open = ctx.bool_val(&step_key, true);
            let mut cur_marked = false;
            let step_nodes: Vec<UiNode> = steps
                .iter()
                .map(|s| {
                    let (glyph, st_tone, suffix) = if s.done {
                        ("✓", Tone::Ok, "")
                    } else if !cur_marked {
                        cur_marked = true;
                        ("◐", Tone::Warn, " (지금)")
                    } else {
                        ("○", Tone::Muted, "")
                    };
                    text_node(format!("{glyph} {}{suffix}", s.text), Some("body"), Some(st_tone))
                })
                .collect();
            live_children.push(UiNode::Collapsible {
                key: Some(step_key.clone()),
                title: format!("{done_n}/{} 하위 단계", steps.len()),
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
                key: None,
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
    }

    if let Some(ref sum) = t.summary
        && !sum.trim().is_empty()
    {
        body.push(text_node(format!("결과: {sum}"), Some("body"), Some(Tone::Ok)));
    }
    if let Some(ev) = evidence_chips(t) {
        body.push(ev);
    }

    UiNode::Card {
        key: Some(format!("todo:{iss_id}:{}", t.n)),
        title: None,
        subtitle: None,
        badge: None,
        badge_tone: None,
        tone: Some(if is_err || is_ask || is_idl {
            Tone::Bad
        } else if is_stl || bucket == "working" {
            Tone::Warn
        } else if bucket == "done" {
            Tone::Muted
        } else {
            Tone::Default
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
        items.push(text_node(
            format!("… {}단계 끝냄 ›", st.past.len() - 2),
            Some("muted"),
            Some(Tone::Muted),
        ));
        &st.past[st.past.len() - 2..]
    } else {
        &st.past
    };
    for p in past_slice {
        items.push(text_node(format!("✓ {p} ›"), Some("body"), Some(Tone::Ok)));
    }
    for (idx, c) in st.cur.iter().enumerate() {
        if idx > 0 {
            items.push(text_node("∥", Some("muted"), Some(Tone::Muted)));
        }
        let glyph = if idx == 0 {
            if st.k == "ask" {
                "? "
            } else if !st.k.is_empty() {
                "! "
            } else {
                "● "
            }
        } else {
            "● "
        };
        let t = if idx == 0 && !st.k.is_empty() {
            live_tone(st.k)
        } else {
            Tone::Warn
        };
        items.push(badge_node(format!("{glyph}{c}"), Some(t), false));
    }
    if !st.next.is_empty() {
        let preview = st.next.iter().take(2).cloned().collect::<Vec<_>>().join(" › ");
        let extra = if st.next.len() > 2 {
            format!(" +{}", st.next.len() - 2)
        } else {
            String::new()
        };
        items.push(text_node(
            format!("다음 {preview}{extra}"),
            Some("muted"),
            Some(Tone::Muted),
        ));
    }
    items.push(badge_node(
        format!("{}/{}", st.done_n, st.total),
        Some(Tone::Default),
        true,
    ));
    Some(hstack("xs", true, items))
}

fn render_timeline(
    ctx: &UiContext,
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
) -> UiNode {
    let dones = sort_dones_chrono(iss);
    let actives = sort_actives_urgency(iss, alerts);
    let remaining = sort_remaining(iss);
    let mut parts: Vec<UiNode> = Vec::new();

    let done_row = |t: &Todo| -> UiNode {
        let mut r_nodes = vec![hstack(
            "xs",
            true,
            vec![
                badge_node("✓", Some(Tone::Ok), false),
                badge_node(format!("#{}", t.n), Some(Tone::Muted), true),
                text_node(t.text.clone(), Some("body"), None),
            ],
        )];
        if let Some(ref sm) = t.summary
            && !sm.trim().is_empty()
        {
            r_nodes.push(text_node(sm.clone(), Some("muted"), Some(Tone::Muted)));
        }
        let mut meta = Vec::new();
        if let Some(ev) = evidence_chips(t) {
            meta.push(ev);
        }
        meta.push(text_node(
            format!(
                "{} · {}",
                short_agent(t.agent.as_deref()),
                rel_time(Some(t.updated.as_str()).filter(|s| !s.is_empty()).or(t.last_heartbeat.as_deref()))
            ),
            Some("mono"),
            Some(Tone::Muted),
        ));
        r_nodes.push(hstack("xs", true, meta));
        vstack("xs", r_nodes)
    };

    if !dones.is_empty() {
        if dones.len() > 3 {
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
                key: Some(done_key.clone()),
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
                .map(|t| render_todo_card(ctx, t, "working", iss.id, alerts, true, None))
                .collect();
            let par_container = if ctx.is_wide() {
                UiNode::Grid {
                    key: None,
                    columns: 2,
                    gap: Some("sm".to_string()),
                    min_col_px: Some(230),
                    children: cards,
                }
            } else {
                vstack("sm", cards)
            };
            parts.push(UiNode::Card {
                key: None,
                title: Some(title),
                subtitle: None,
                badge: Some(format!("병렬 {}", actives.len())),
                badge_tone: Some(Tone::Info),
                tone: Some(Tone::Warn),
                header_extra: vec![],
                children: vec![par_container],
            });
        } else {
            parts.push(render_todo_card(
                ctx,
                actives[0],
                "working",
                iss.id,
                alerts,
                false,
                None,
            ));
        }
    }

    if !remaining.is_empty() {
        let mut rem_nodes = vec![text_node(
            format!("아직 안 한 일 {}", remaining.len()),
            Some("muted"),
            Some(Tone::Muted),
        )];
        for t in &remaining {
            let mut row = vec![
                badge_node(format!("#{}", t.n), Some(Tone::Muted), true),
                text_node(t.text.clone(), Some("body"), None),
            ];
            if let Some(ref ph) = t.phase {
                row.push(badge_node(ph.clone(), None, false));
            }
            rem_nodes.push(hstack("xs", true, row));
            let ag = short_agent(t.agent.as_deref());
            let note = t
                .progress_note
                .as_deref()
                .unwrap_or("아직 시작하지 않았습니다");
            rem_nodes.push(text_node(
                format!("{} · {note}", if ag.is_empty() { "담당 없음" } else { &ag }),
                Some("muted"),
                Some(Tone::Muted),
            ));
        }
        parts.push(vstack("xs", rem_nodes));
    }

    if parts.is_empty() {
        text_node("등록된 TODO가 없습니다.", Some("muted"), Some(Tone::Muted))
    } else {
        vstack("sm", parts)
    }
}

fn render_collapsed_summary(
    iss: &IssueTracking,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
) -> Vec<UiNode> {
    let dones = sort_dones_chrono(iss);
    let actives = sort_actives_urgency(iss, alerts);
    if iss.status == "closed" {
        let mut row = vec![
            badge_node("☑ 모두 끝남", Some(Tone::Ok), false),
            text_node(
                rel_time(iss.closed.as_deref().or(Some(iss.updated.as_str()))),
                Some("muted"),
                Some(Tone::Muted),
            ),
        ];
        if let Some(last) = dones.last()
            && let Some(ev) = evidence_chips(last)
        {
            row.push(ev);
        }
        return vec![hstack("xs", true, row)];
    }
    if actives.len() >= 2 {
        let mut lines: Vec<UiNode> = actives
            .iter()
            .take(3)
            .map(|t| {
                let lv = todo_live_info(t, alerts);
                let k = lv.as_ref().map(|x| x.kind).unwrap_or("act");
                let is_att = k != "act";
                let mut row = Vec::new();
                if let Some(ref ag) = t.agent {
                    row.push(focus_agent_button(ag, live_tone(k)));
                } else {
                    row.push(badge_node("미배정", Some(Tone::Muted), true));
                }
                if is_att && let Some(ref l) = lv {
                    row.push(badge_node(l.label.clone(), Some(live_tone(k)), false));
                }
                if let Some(tool) = last_tool_text(t) {
                    row.push(text_node(tool, Some("code"), Some(Tone::Info)));
                }
                if !is_att {
                    row.push(text_node(
                        rel_time(t.last_heartbeat.as_deref().or(Some(t.updated.as_str()))),
                        Some("muted"),
                        Some(Tone::Muted),
                    ));
                }
                if let Some(wt) = worktree_chip(t) {
                    row.push(wt);
                }
                hstack("xs", true, row)
            })
            .collect();
        if actives.len() > 3 {
            lines.push(text_node(
                format!("외 {}개 작업 중", actives.len() - 3),
                Some("muted"),
                Some(Tone::Muted),
            ));
        }
        return lines;
    }
    if let Some((Some(t), info)) = issue_attention(iss, alerts) {
        let mut row = vec![badge_node(info.label, Some(live_tone(info.kind)), false)];
        if let Some(tool) = last_tool_text(t) {
            row.push(text_node(tool, Some("code"), Some(Tone::Info)));
        }
        let ag = short_agent(t.agent.as_deref());
        row.push(text_node(
            format!("· {}", if ag.is_empty() { "미배정" } else { &ag }),
            Some("muted"),
            Some(Tone::Muted),
        ));
        return vec![hstack("xs", true, row)];
    }
    if let Some(first) = actives.first() {
        let mut row = Vec::new();
        if let Some(tool) = last_tool_text(first) {
            row.push(text_node(tool, Some("code"), Some(Tone::Info)));
        }
        let ag = short_agent(first.agent.as_deref());
        row.push(text_node(
            format!(
                "{} · {}",
                rel_time(first.last_heartbeat.as_deref().or(Some(first.updated.as_str()))),
                if ag.is_empty() { "미배정" } else { &ag }
            ),
            Some("muted"),
            Some(Tone::Muted),
        ));
        if let Some(wt) = worktree_chip(first) {
            row.push(wt);
        }
        return vec![hstack("xs", true, row)];
    }
    vec![text_node(
        "대기 · 작업 중인 TODO가 없습니다",
        Some("muted"),
        Some(Tone::Muted),
    )]
}

fn render_issue_card(
    ctx: &UiContext,
    iss: &IssueTracking,
    meta: &ProjectMeta,
    alerts: Option<&HashMap<i64, &TrackingAlert>>,
    group_proj: &str,
    density: &str,
) -> UiNode {
    let att = issue_attention(iss, alerts);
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

    let stages = compute_dynamic_stages(iss, alerts);
    let doing_n = iss.working.iter().filter(|t| t.state == "doing").count();
    let card_tone = if iss.status == "closed" {
        Tone::Muted
    } else if let Some((_, ref info)) = att {
        live_tone(info.kind)
    } else {
        Tone::Default
    };

    let mut header_extra = Vec::new();
    let extra_projs: Vec<&String> = meta.projects.iter().filter(|p| p.as_str() != group_proj).collect();
    if !extra_projs.is_empty() || !meta.loc.is_empty() {
        let p_str = extra_projs.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" + ");
        let lbl = match (p_str.is_empty(), meta.loc.is_empty()) {
            (false, false) => format!("{p_str} · {}", meta.loc),
            (false, true) => p_str,
            (true, false) => meta.loc.clone(),
            (true, true) => String::new(),
        };
        if !lbl.is_empty() {
            header_extra.push(UiNode::Badge {
                key: None,
                label: lbl,
                tone: Some(Tone::Default),
                dot: !extra_projs.is_empty(),
                color: extra_projs.first().map(|p| proj_color(p).to_string()),
                mono: false,
            });
        }
    }
    if doing_n >= 2 {
        header_extra.push(badge_node(format!("병렬 {doing_n}"), Some(Tone::Info), false));
    }

    let (stage_badge, stage_tone) = if open {
        (None, None)
    } else if iss.status == "closed" {
        (Some(format!("✓ 완료 {}/{}", stages.done_n, stages.total)), Some(Tone::Ok))
    } else if let Some(first_cur) = stages.cur.first() {
        let extra = if stages.cur.len() > 1 {
            format!(" 외 {}", stages.cur.len() - 1)
        } else {
            String::new()
        };
        let st = att.as_ref().map(|(_, i)| live_tone(i.kind)).unwrap_or(Tone::Warn);
        (Some(format!("{first_cur}{extra} {}/{}", stages.done_n, stages.total)), Some(st))
    } else {
        let st = att.as_ref().map(|(_, i)| live_tone(i.kind)).unwrap_or(Tone::Default);
        (Some(format!("TODO {}/{}", stages.done_n, stages.total)), Some(st))
    };

    let children = if open {
        let mut body = Vec::new();
        if let Some(strip) = render_stage_strip(&stages) {
            body.push(strip);
        }
        body.push(render_timeline(ctx, iss, alerts));
        body
    } else {
        vec![]
    };

    let summary = if open {
        vec![]
    } else {
        render_collapsed_summary(iss, alerts)
    };

    UiNode::Collapsible {
        key: Some(format!("issue:{}", iss.id)),
        title: format!("#{} {}", iss.id, iss.title),
        subtitle: None,
        open,
        tone: Some(card_tone),
        badge: stage_badge,
        badge_tone: stage_tone,
        color: Some(proj_color(&meta.project).to_string()),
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
    if layout == "board" && !ctx.is_wide() {
        layout = "list".to_string();
    }
    let query = ctx.str_val("issue_q", "");
    let q_low = query.trim().to_ascii_lowercase();

    let tr = state.db.get_tracking(Some(&status), None).await?;
    let all_agents: Vec<&RuntimeAgent> = cross.agents_by_runtime.values().flatten().collect();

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
            let att = issue_attention(iss, alerts);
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
                2
            } else if stalled_set.contains(&iss.id) {
                3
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
                if let Some(ref pn) = t.progress_note {
                    hay.push(' ');
                    hay.push_str(pn);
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

    // Controls: status, density, layout
    let seg_btn = |label: &str, pressed: bool, action: super::UiAction| UiNode::Button {
        key: None,
        label: label.to_string(),
        variant: Some("chip".to_string()),
        size: Some("sm".to_string()),
        pressed,
        disabled: false,
        write_gated: false,
        badge: None,
        tone: None,
        action,
    };

    let mut header_extra = vec![
        seg_btn("열린 이슈", status == "open", act_set("issue_status", json!("open"))),
        seg_btn("전체", status == "all", act_set("issue_status", json!("all"))),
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
    ];
    if ctx.is_wide() {
        header_extra.push(seg_btn("칸반", layout == "board", act_set("issue_layout", json!("board"))));
    }
    header_extra.push(seg_btn("목록", layout == "list", act_set("issue_layout", json!("list"))));
    header_extra.push(seg_btn("에이전트별", layout == "agent", act_set("issue_layout", json!("agent"))));

    let fleet_btn = |k: &str, label: String, n: usize, tone: Option<Tone>| {
        let next = if fleet == k && k != "all" { "all" } else { k };
        UiNode::Button {
            key: None,
            label,
            variant: Some("chip".to_string()),
            size: Some("sm".to_string()),
            pressed: fleet == k,
            disabled: false,
            write_gated: false,
            badge: Some(n.to_string()),
            tone,
            action: act_set("issue_fleet", json!(next)),
        }
    };
    let fleet_bar = hstack(
        "xs",
        true,
        vec![
            fleet_btn("all", "전체".to_string(), vis.len(), None),
            fleet_btn(
                "att",
                if cnt_att > 0 { "확인 필요" } else { "✓ 확인 필요" }.to_string(),
                cnt_att,
                Some(if cnt_att > 0 { Tone::Bad } else { Tone::Ok }),
            ),
            fleet_btn("run", "진행 중".to_string(), cnt_run, None),
            fleet_btn("done", "완료".to_string(), cnt_done, None),
        ],
    );

    let toolbar = hstack(
        "sm",
        true,
        vec![
            UiNode::Input {
                key: "issue_q".to_string(),
                label: None,
                value: query,
                placeholder: Some("이슈 · TODO · 단계 · 에이전트 · 프로젝트 찾기".to_string()),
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
                    SelectOption { value: "proj".to_string(), label: "프로젝트별".to_string() },
                    SelectOption { value: "attn".to_string(), label: "확인 필요 우선".to_string() },
                    SelectOption { value: "act".to_string(), label: "최근 활동순".to_string() },
                    SelectOption { value: "no".to_string(), label: "번호순".to_string() },
                ],
                disabled: false,
                on_change: Some(act_set("issue_sort", json!("$value"))),
            },
        ],
    );

    let cmp_enriched = |mode: &str, a: &&Enriched<'_>, b: &&Enriched<'_>| -> std::cmp::Ordering {
        match mode {
            "no" => b.iss.id.cmp(&a.iss.id),
            "act" => ts_ms(Some(b.iss.updated.as_str())).cmp(&ts_ms(Some(a.iss.updated.as_str()))),
            _ => a
                .urg
                .cmp(&b.urg)
                .then_with(|| ts_ms(Some(b.iss.updated.as_str())).cmp(&ts_ms(Some(a.iss.updated.as_str())))),
        }
    };

    let content_node = if vis.is_empty() {
        empty_card(
            "조건에 맞는 이슈가 없습니다",
            Some("검색어를 바꾸거나 지워 보세요."),
            Some(UiNode::Button {
                key: None,
                label: "검색 · 거르기 지우기".to_string(),
                variant: Some("default".to_string()),
                size: Some("sm".to_string()),
                pressed: false,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set_many(&[("issue_fleet", json!("all")), ("issue_q", json!(""))], None),
            }),
        )
    } else if shown.is_empty() {
        let (title, desc) = if fleet == "att" {
            (
                "✓ 지금 확인할 이슈가 없습니다",
                Some("오류 · 정체 · 답 필요 · 미보고 종료가 생기면 프로젝트 묶음 맨 위에 표시됩니다."),
            )
        } else {
            ("이 상태에 해당하는 이슈가 없습니다", None)
        };
        empty_card(
            title,
            desc,
            Some(UiNode::Button {
                key: None,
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
    } else if layout == "agent" {
        let mut by_ag: BTreeMap<String, Vec<UiNode>> = BTreeMap::new();
        for e in &shown {
            let alerts = alerts_by_issue.get(&e.iss.id);
            for (bk, list) in [
                ("working", &e.iss.working),
                ("remaining", &e.iss.remaining),
                ("done", &e.iss.done),
            ] {
                for t in list {
                    let ag = short_agent(t.agent.as_deref());
                    let key = if ag.is_empty() { "미배정".to_string() } else { ag };
                    let pref = format!("[#{}]", e.iss.id);
                    by_ag.entry(key).or_default().push(render_todo_card(
                        ctx,
                        t,
                        bk,
                        e.iss.id,
                        alerts,
                        false,
                        Some(&pref),
                    ));
                }
            }
        }
        let groups: Vec<UiNode> = by_ag
            .into_iter()
            .map(|(ag, items)| {
                let cnt = items.len();
                UiNode::Card {
                    key: Some(format!("ag_grp:{ag}")),
                    title: Some(ag),
                    subtitle: None,
                    badge: Some(format!("{cnt}건")),
                    badge_tone: None,
                    tone: None,
                    header_extra: vec![],
                    children: vec![vstack("sm", items)],
                }
            })
            .collect();
        vstack("md", groups)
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
            out.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| b.3.cmp(&a.3)).then_with(|| a.0.cmp(&b.0)));
            out
        }

        const SECS: &[(&str, &str, Tone)] = &[
            ("att", "확인 필요", Tone::Bad),
            ("run", "진행 중", Tone::Warn),
            ("done", "완료", Tone::Ok),
        ];

        if layout == "board" {
            // D3=1 Web Kanban: Project rows x 3 status columns using Grid(columns=3)
            let groups = build_proj_groups(&shown, &cmp_enriched);
            let mut rows_nodes: Vec<UiNode> = vec![UiNode::Grid {
                key: Some("kanban_hdr".to_string()),
                columns: 3,
                gap: Some("md".to_string()),
                min_col_px: None,
                children: SECS
                    .iter()
                    .map(|&(k, lb, tone)| {
                        let n = shown.iter().filter(|x| x.bk == k).count();
                        UiNode::Card {
                            key: None,
                            title: Some(lb.to_string()),
                            subtitle: None,
                            badge: Some(n.to_string()),
                            badge_tone: Some(tone),
                            tone: Some(tone),
                            header_extra: vec![],
                            children: vec![],
                        }
                    })
                    .collect(),
            }];

            for (p, list, _, _) in groups {
                let att_n = list.iter().filter(|x| x.bk == "att").count();
                let mut lane_hdr = vec![
                    UiNode::Badge {
                        key: None,
                        label: p.clone(),
                        tone: Some(Tone::Default),
                        dot: true,
                        color: Some(proj_color(&p).to_string()),
                        mono: false,
                    },
                    text_node(format!("{}건", list.len()), Some("muted"), Some(Tone::Muted)),
                ];
                if att_n > 0 {
                    lane_hdr.push(badge_node(format!("확인 필요 {att_n}"), Some(Tone::Bad), false));
                }
                rows_nodes.push(hstack("xs", true, lane_hdr));
                let cols: Vec<UiNode> = SECS
                    .iter()
                    .map(|&(k, _, _)| {
                        let cards: Vec<UiNode> = list
                            .iter()
                            .filter(|x| x.bk == k)
                            .map(|x| {
                                render_issue_card(
                                    ctx,
                                    x.iss,
                                    &x.meta,
                                    alerts_by_issue.get(&x.iss.id),
                                    &p,
                                    &density,
                                )
                            })
                            .collect();
                        vstack("sm", cards)
                    })
                    .collect();
                rows_nodes.push(UiNode::Grid {
                    key: Some(format!("kanban_row:{p}")),
                    columns: 3,
                    gap: Some("md".to_string()),
                    min_col_px: None,
                    children: cols,
                });
            }
            vstack("sm", rows_nodes)
        } else {
            let wrap_cards = |cards: Vec<UiNode>| -> UiNode {
                if ctx.is_wide() {
                    UiNode::Grid {
                        key: None,
                        columns: 2,
                        gap: Some("sm".to_string()),
                        min_col_px: Some(320),
                        children: cards,
                    }
                } else {
                    vstack("sm", cards)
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
                            hextra.push(badge_node(format!("확인 필요 {att_n}"), Some(Tone::Bad), false));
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
                vstack("md", nodes)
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
                vstack("md", nodes)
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
                                "",
                                &density,
                            )
                        })
                        .collect(),
                )
            }
        }
    };

    Ok(UiNode::Card {
        key: Some("panel_issues".to_string()),
        title: Some("이슈 · TODO".to_string()),
        subtitle: Some("/api/v1/tracking".to_string()),
        badge: Some(format!("{}건", shown.len())),
        badge_tone: None,
        tone: None,
        header_extra,
        children: vec![fleet_bar, toolbar, content_node],
    })
}
