use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, FixedOffset, Timelike, Utc};
use omode_common::{
    CrossViewResponse, Doc, IssueTracking, Question, RuntimeAgent, Todo, TodoLiveness,
    TrackingOverview,
};
use serde_json::{Map, Value, json};

use crate::db::HubError;
use crate::server::AppState;

use super::{
    Tone, UiContext, UiNode, act_client, act_server, act_set, act_set_many,
    badge_node, effective_agent_role, empty_card, hms_time, hstack, is_permanent_agent,
    pct_encode_query, question_part_id, short_agent, short_doc_label, text_node, vstack,
};

fn filter_chip(label: &str, pressed: bool, action: super::UiAction) -> UiNode {
    UiNode::Button {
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

fn truncate(s: &str, max_chars: usize) -> String {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        format!("{out}…")
    } else {
        out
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

fn fmt_dur_short(secs: i64) -> String {
    if secs < 45 {
        "방금".to_string()
    } else if secs < 3600 {
        format!("{}분", (secs / 60).max(1))
    } else if secs < 86400 {
        format!("{}시간", secs / 3600)
    } else {
        format!("{}일", secs / 86400)
    }
}

fn kst_offset() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).expect("valid UTC+9 offset")
}

fn kst_date_group(iso: &str, today_kst: chrono::NaiveDate) -> String {
    let Ok(dt) = DateTime::parse_from_rfc3339(iso) else {
        return "날짜 없음".to_string();
    };
    let d = dt.with_timezone(&kst_offset()).date_naive();
    let delta = (today_kst - d).num_days();
    if delta == 0 {
        "오늘".to_string()
    } else if delta == 1 {
        "어제".to_string()
    } else {
        format!("{}월 {}일", d.month(), d.day())
    }
}

fn kst_mm_dd(iso: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(iso).ok()?;
    let k = dt.with_timezone(&kst_offset());
    Some(format!("{:02}-{:02}", k.month(), k.day()))
}

fn kst_time_or_date(iso: &str, today_kst: chrono::NaiveDate) -> String {
    let Ok(dt) = DateTime::parse_from_rfc3339(iso) else {
        return "-".to_string();
    };
    let k = dt.with_timezone(&kst_offset());
    if k.date_naive() == today_kst {
        format!("{:02}:{:02}", k.hour(), k.minute())
    } else {
        format!("{:02}-{:02}", k.month(), k.day())
    }
}

fn extract_opt_labels(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|o| {
                    if let Some(s) = o.as_str() {
                        s.to_string()
                    } else {
                        o.get("label")
                            .or_else(|| o.get("text"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| o.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_bare_choice_label(s: &str) -> bool {
    let trimmed = s.trim();
    if let Some(num) = trimmed.strip_suffix('번') {
        return !num.is_empty() && num.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn strip_part_key_prefix(line: &str) -> &str {
    if let Some((head, rest)) = line.split_once(':') {
        let h = head.trim();
        if h.len() >= 2
            && matches!(h.as_bytes()[0], b'D' | b'd' | b'P' | b'p')
            && h[1..].bytes().all(|b| b.is_ascii_digit())
        {
            return rest.trim();
        }
    }
    line.trim()
}

fn strip_etc_prefix(s: &str) -> &str {
    let t = s.trim();
    for p in ["기타 — ", "기타 —", "기타 - ", "기타 -", "기타: ", "기타:"] {
        if let Some(rest) = t.strip_prefix(p) {
            return rest.trim();
        }
    }
    t
}

fn unwrap_numbered_choice(s: &str) -> &str {
    let t = s.trim();
    let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &t[digits..];
        let trimmed_rest = rest.trim_start();
        if let Some(inner) = trimmed_rest
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
        {
            let inner = inner.trim();
            if !inner.is_empty() {
                return inner;
            }
        }
        for sep in ["—", "-", ".", ")"] {
            if let Some(tail) = trimmed_rest.strip_prefix(sep) {
                let has_boundary = sep == ")"
                    || rest.starts_with(char::is_whitespace)
                    || tail.starts_with(char::is_whitespace);
                if has_boundary {
                    let cleaned = tail.trim();
                    if !cleaned.is_empty() {
                        return cleaned;
                    }
                }
            }
        }
    }
    t
}

fn collapse_single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_conclusion_fragment(s: &str) -> String {
    let mut cur = s.trim();
    for _ in 0..3 {
        let next = unwrap_numbered_choice(strip_etc_prefix(strip_part_key_prefix(cur)));
        if next == cur {
            break;
        }
        cur = next;
    }
    collapse_single_line(cur)
}

fn extract_clean_conclusion_picks(raw: &str) -> (Vec<String>, Vec<String>) {
    let mut items: Vec<String> = Vec::new();
    let mut extra_notes: Vec<String> = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with("[o-mode ") && line.contains("] 답변") {
            continue;
        }
        if let Some(note) = line
            .strip_prefix("추가 지시:")
            .or_else(|| line.strip_prefix("추가 지시 :"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            extra_notes.push(collapse_single_line(note));
            continue;
        }
        let cleaned = clean_conclusion_fragment(line);
        if !cleaned.is_empty() && !items.contains(&cleaned) {
            items.push(cleaned);
        }
    }
    (items, extra_notes)
}

fn summarize_doc_last_answer(la: &Value) -> String {
    let raw = la
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| la.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(txt) = raw {
        let (items, extra_notes) = extract_clean_conclusion_picks(txt);
        if !items.is_empty() {
            return items.join(" · ");
        }
        if !extra_notes.is_empty() {
            return extra_notes.join(" · ");
        }
    }

    let fallback = resolve_choice_label(la, &[]);
    clean_conclusion_fragment(&fallback)
}

fn resolve_choice_label(ans: &Value, opts: &[String]) -> String {
    if let Some(txt) = ans
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && ans.get("choice").and_then(Value::as_i64).is_none()
    {
        return if txt.starts_with("기타") {
            txt.to_string()
        } else {
            format!("기타 — {txt}")
        };
    }
    if let Some(lbl) = ans
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_bare_choice_label(s))
    {
        return unwrap_numbered_choice(lbl).to_string();
    }
    if let Some(c) = ans.get("choice").and_then(Value::as_i64)
        && let Ok(idx) = usize::try_from(c - 1)
        && let Some(opt_lbl) = opts.get(idx)
    {
        return opt_lbl.clone();
    }
    if let Some(lbl) = ans
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return unwrap_numbered_choice(lbl).to_string();
    }
    if let Some(c) = ans.get("choice").and_then(Value::as_i64) {
        return format!("{c}번");
    }
    if let Some(s) = ans.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return unwrap_numbered_choice(s).to_string();
    }
    String::new()
}

/// One answered part: resolved label plus the options shown to the user.
struct AnswerPart {
    pid: String,
    chosen: String,
    opts: Vec<String>,
    chosen_choice: Option<i64>,
    rec: Option<i64>,
}

/// 1-based index of the option the answer picked; `None` for custom (`기타`) text.
fn resolve_chosen_choice(ans: &Value, opts: &[String], chosen: &str) -> Option<i64> {
    if let Some(c) = ans.get("choice").and_then(Value::as_i64) {
        return (1 <= c && (c as usize) <= opts.len()).then_some(c);
    }
    if ans
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty())
    {
        return None;
    }
    let want = unwrap_numbered_choice(chosen).trim();
    opts.iter()
        .position(|o| o.trim() == want)
        .map(|i| (i + 1) as i64)
}

/// Normalizes `q.answer.parts` from either JSON Object (`{"D1": {...}}`)
/// or JSON Array (`[{"key": "D1", ...}]`, as stored by `POST /api/v1/docs/answer`)
/// into ordered [`AnswerPart`]s.
fn extract_answer_parts(q: &Question) -> Vec<AnswerPart> {
    let Some(raw_parts) = q.answer.as_ref().and_then(|a| a.get("parts")) else {
        return Vec::new();
    };

    let mut entries: Vec<(String, &Value)> = Vec::new();
    match raw_parts {
        Value::Object(map) => {
            for (k, v) in map {
                let pid = k.trim();
                if !pid.is_empty() {
                    entries.push((pid.to_string(), v));
                }
            }
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                let pid = question_part_id(v, i);
                entries.push((pid, v));
            }
        }
        _ => return Vec::new(),
    }
    if entries.is_empty() {
        return Vec::new();
    }

    let mut part_order: Vec<(String, Vec<String>, Option<i64>)> = Vec::new();
    if let Some(p_arr) = q.parts.as_ref().and_then(Value::as_array) {
        for (i, p) in p_arr.iter().enumerate() {
            let pid = question_part_id(p, i);
            let rec = p.get("rec").and_then(Value::as_i64);
            part_order.push((pid, extract_opt_labels(p.get("opts")), rec));
        }
    }
    for (pid, _) in &entries {
        if !part_order.iter().any(|(k, _, _)| k.eq_ignore_ascii_case(pid)) {
            part_order.push((pid.clone(), Vec::new(), None));
        }
    }

    let mut out = Vec::with_capacity(entries.len());
    for (pid, opts, rec) in part_order {
        let Some((actual_pid, p_ans)) = entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&pid))
        else {
            continue;
        };
        let chosen = resolve_choice_label(p_ans, &opts);
        if !chosen.is_empty() {
            let chosen_choice = resolve_chosen_choice(p_ans, &opts, &chosen);
            out.push(AnswerPart {
                pid: actual_pid.clone(),
                chosen,
                opts,
                chosen_choice,
                rec,
            });
        }
    }
    out
}

fn doc_link_btn(key: &str, doc: &str) -> UiNode {
    let doc_label = short_doc_label(doc);
    UiNode::Button {
        key: Some(key.to_string()),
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
    }
}

// =========================================================================
// 질문 tab — MOCK-006 v3 (Claude Code multi-part batch + decision log)
// =========================================================================

pub(crate) fn build_questions_tab(ctx: &UiContext, all: &[Question]) -> UiNode {
    let q_filter_raw = ctx.str_val("q_filter", "open");
    let is_log = q_filter_raw == "log" || q_filter_raw == "answered";
    let q_search = ctx.str_val("q_search", "");
    let q_low = q_search.trim().to_ascii_lowercase();

    let mut open_list: Vec<&Question> = all.iter().filter(|q| q.status == "open").collect();
    // Oldest-first waiting queue per MOCK-006 v3
    open_list.sort_by(|a, b| {
        ts_ms(Some(&a.created))
            .cmp(&ts_ms(Some(&b.created)))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut answered_list: Vec<&Question> = all.iter().filter(|q| q.status != "open").collect();
    // Newest-first decision log
    answered_list.sort_by(|a, b| {
        ts_ms(b.answered.as_deref().or(Some(&b.created)))
            .cmp(&ts_ms(a.answered.as_deref().or(Some(&a.created))))
            .then_with(|| b.id.cmp(&a.id))
    });

    // Count expanded decision log rows for accurate badge
    let log_total: usize = answered_list
        .iter()
        .map(|q| extract_answer_parts(q).len().max(1))
        .sum();

    let seg = UiNode::Stack {
        key: Some("m6_qseg".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![
            UiNode::Button {
                key: Some("m6_qseg:open".to_string()),
                label: format!("대기 {}", open_list.len()),
                variant: Some("seg".to_string()),
                size: Some("sm".to_string()),
                pressed: !is_log,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("q_filter", json!("open")),
            },
            UiNode::Button {
                key: Some("m6_qseg:log".to_string()),
                label: format!("결정 기록 {log_total}"),
                variant: Some("seg".to_string()),
                size: Some("sm".to_string()),
                pressed: is_log,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("q_filter", json!("log")),
            },
        ],
    };

    let body_nodes: Vec<UiNode> = if !is_log {
        if open_list.is_empty() {
            vec![keyed_text(
                "m6_empty",
                "기다리는 질문이 없습니다.",
                Some(Tone::Muted),
            )]
        } else {
            open_list
                .into_iter()
                .take(30)
                .map(|item| render_open_question_card(ctx, item))
                .collect()
        }
    } else {
        let today_kst = Utc::now().with_timezone(&kst_offset()).date_naive();
        let search_input = UiNode::Input {
            key: "q_search".to_string(),
            label: None,
            value: q_search,
            placeholder: Some("고른 안 · 문서 ID · 이슈 찾기".to_string()),
            input_type: Some("search".to_string()),
            mono: false,
            disabled: false,
            on_change: Some(act_set("q_search", json!("$value"))),
            on_submit: None,
        };

        struct LogRow<'a> {
            qid: i64,
            idx: usize,
            chosen: String,
            meta_txt: String,
            doc: Option<&'a str>,
            ts: &'a str,
            hay: String,
            opts: Vec<String>,
            chosen_choice: Option<i64>,
            rec: Option<i64>,
        }

        let mut rows: Vec<LogRow<'_>> = Vec::new();
        for q in &answered_list {
            let ts = q.answered.as_deref().unwrap_or(&q.created);
            let time_s = kst_time_or_date(ts, today_kst);
            let doc_str = q.doc.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let id_prefix = doc_str
                .map(short_doc_label)
                .unwrap_or_else(|| format!("Q{}", q.id));
            let iss_bit = q.issue.map(|n| format!(" · #{n}")).unwrap_or_default();

            let ans_parts = extract_answer_parts(q);

            if !ans_parts.is_empty() {
                for (idx, part) in ans_parts.into_iter().enumerate() {
                    let AnswerPart { pid, chosen, opts, chosen_choice, rec } = part;
                    let meta_txt = format!("{id_prefix} {pid}{iss_bit} · {time_s}");
                    let hay = format!("{chosen} {} {meta_txt} Q{} {}", opts.join(" "), q.id, q.text)
                        .to_ascii_lowercase();
                    rows.push(LogRow {
                        qid: q.id,
                        idx,
                        chosen,
                        meta_txt,
                        doc: doc_str,
                        ts,
                        hay,
                        opts,
                        chosen_choice,
                        rec,
                    });
                }
            } else {
                let opts = extract_opt_labels(q.opts.as_ref());
                let chosen = q
                    .answer
                    .as_ref()
                    .map(|a| resolve_choice_label(a, &opts))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "답변 완료".to_string());
                let chosen_choice = q
                    .answer
                    .as_ref()
                    .and_then(|a| resolve_chosen_choice(a, &opts, &chosen));
                let meta_txt = format!("{id_prefix}{iss_bit} · {time_s}");
                let hay = format!("{chosen} {} {meta_txt} Q{} {}", opts.join(" "), q.id, q.text)
                    .to_ascii_lowercase();
                rows.push(LogRow {
                    qid: q.id,
                    idx: 0,
                    chosen,
                    meta_txt,
                    doc: doc_str,
                    ts,
                    hay,
                    rec: q.rec,
                    chosen_choice,
                    opts,
                });
            }
        }

        let filtered_rows: Vec<LogRow<'_>> = rows
            .into_iter()
            .filter(|r| q_low.is_empty() || r.hay.contains(&q_low))
            .take(80)
            .collect();

        let mut out = vec![search_input];
        if filtered_rows.is_empty() {
            out.push(keyed_text(
                "m6_empty",
                if q_low.is_empty() {
                    "결정 기록이 아직 없습니다."
                } else {
                    "검색과 맞는 결정 기록이 없습니다."
                },
                Some(Tone::Muted),
            ));
        } else {
            let mut cur_grp: Option<String> = None;
            for r in filtered_rows {
                let grp = kst_date_group(r.ts, today_kst);
                if cur_grp.as_deref() != Some(grp.as_str()) {
                    out.push(keyed_text("m6_sh:log", grp.clone(), Some(Tone::Muted)));
                    cur_grp = Some(grp);
                }
                let mut row_children = vec![keyed_text("m6_lr_ch", r.chosen, Some(Tone::Ok))];
                if !r.opts.is_empty() {
                    let opt_nodes = r
                        .opts
                        .iter()
                        .enumerate()
                        .map(|(i, lbl)| {
                            let n = (i + 1) as i64;
                            let picked = r.chosen_choice == Some(n);
                            let sel = if picked { "sel" } else { "dim" };
                            let rec = if r.rec == Some(n) { ":rec" } else { "" };
                            keyed_text(
                                format!("m6_lr_opt:{n}:{sel}{rec}"),
                                format!("{n}. {lbl}"),
                                Some(if picked { Tone::Ok } else { Tone::Muted }),
                            )
                        })
                        .collect();
                    row_children.push(UiNode::Stack {
                        key: Some("m6_lr_opts".to_string()),
                        dir: "v".to_string(),
                        gap: Some("xs".to_string()),
                        wrap: false,
                        align: None,
                        justify: None,
                        pad: None,
                        tone: None,
                        indent: None,
                        children: opt_nodes,
                    });
                }
                let mut mt_children = vec![keyed_text("m6_lr_meta", r.meta_txt, Some(Tone::Muted))];
                if let Some(d) = r.doc {
                    mt_children.push(doc_link_btn("m6_lr_doc", d));
                }
                row_children.push(UiNode::Stack {
                    key: Some("m6_lr_mt".to_string()),
                    dir: "h".to_string(),
                    gap: Some("xs".to_string()),
                    wrap: false,
                    align: Some("center".to_string()),
                    justify: Some("between".to_string()),
                    pad: None,
                    tone: None,
                    indent: None,
                    children: mt_children,
                });
                out.push(UiNode::Stack {
                    key: Some(format!("m6_lr:{}:{}", r.qid, r.idx)),
                    dir: "v".to_string(),
                    gap: Some("xs".to_string()),
                    wrap: false,
                    align: None,
                    justify: None,
                    pad: None,
                    tone: None,
                    indent: None,
                    children: row_children,
                });
            }
        }
        out
    };

    let mut children = vec![seg];
    children.extend(body_nodes);

    UiNode::Stack {
        key: Some("panel_questions".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children,
    }
}

fn render_open_question_card(ctx: &UiContext, item: &Question) -> UiNode {
    let qid = item.id;
    let wait_s = age_secs(Some(&item.created));
    let wait_label = fmt_dur_short(wait_s);
    let wait_tone = if wait_s >= 600 { Tone::Bad } else { Tone::Warn };

    let mut sub_bits: Vec<String> = Vec::new();
    if let Some(iss) = item.issue {
        sub_bits.push(format!("#{iss}"));
    }
    if let Some(ref from_uri) = item.from {
        let s = short_agent(Some(from_uri));
        if !s.is_empty() {
            sub_bits.push(s);
        }
    }
    let subtitle = (!sub_bits.is_empty()).then(|| sub_bits.join(" · "));

    let doc_opt = item.doc.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let parts_arr = item
        .parts
        .as_ref()
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());

    let mut header_extra = Vec::new();
    let mut children = Vec::new();

    if let Some(parts) = parts_arr {
        // Multi-part Claude-Code-style tabbed batch submit
        struct PartSpec {
            pid: String,
            text: String,
            opts: Vec<String>,
            rec: Option<i64>,
            picked_int: Option<i64>,
            own_text: Option<String>,
            empty_own_attempt: bool,
            is_done: bool,
        }

        let mut specs: Vec<PartSpec> = Vec::with_capacity(parts.len());
        for (idx, part) in parts.iter().enumerate() {
            let pid = question_part_id(part, idx);
            let p_text = part
                .get("text")
                .or_else(|| part.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let p_opts = extract_opt_labels(part.get("opts"));
            let p_rec = part.get("rec").and_then(Value::as_i64);

            let pick_key = format!("qpick:{qid}:{pid}");
            let own_key = format!("qown:{qid}:{pid}");
            let picked_val = ctx.ui_state.get(&pick_key);
            let picked_int = picked_val.and_then(Value::as_i64);
            let picked_own = picked_val.and_then(Value::as_str) == Some("own");
            let own_text = if picked_own {
                ctx.ui_state
                    .get(&own_key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            let empty_own_attempt = picked_own && own_text.is_none();
            let is_done = picked_int.is_some() || own_text.is_some();
            specs.push(PartSpec {
                pid,
                text: p_text,
                opts: p_opts,
                rec: p_rec,
                picked_int,
                own_text,
                empty_own_attempt,
                is_done,
            });
        }

        let done_cnt = specs.iter().filter(|s| s.is_done).count();
        let all_done = done_cnt == specs.len();
        let tab_key = format!("qtab:{qid}");
        let empty_own_pid = specs
            .iter()
            .find(|s| s.empty_own_attempt)
            .map(|s| s.pid.clone());
        let active_tab = if let Some(ref pid) = empty_own_pid {
            pid.clone()
        } else {
            ctx.ui_state
                .get(&tab_key)
                .and_then(Value::as_str)
                .filter(|t| *t == "__submit" || specs.iter().any(|s| s.pid == *t))
                .map(str::to_string)
                .unwrap_or_else(|| specs[0].pid.clone())
        };

        // Tab bar: ☐ D1 · ☐ D2 · ➤ 제출 [+ doc link]
        let empty_pick_key = empty_own_pid
            .as_deref()
            .map(|pid| format!("qpick:{qid}:{pid}"));
        let tab_switch_action = |target: &str| {
            if let Some(ref epk) = empty_pick_key
                && empty_own_pid.as_deref() != Some(target)
            {
                act_set_many(&[(&tab_key, json!(target)), (epk, Value::Null)], None)
            } else {
                act_set(&tab_key, json!(target))
            }
        };
        let mut qtabs_children: Vec<UiNode> = specs
            .iter()
            .map(|sp| UiNode::Button {
                key: Some(format!(
                    "m6_qtab:{qid}:{}:{}",
                    sp.pid,
                    if sp.is_done { "done" } else { "todo" }
                )),
                label: sp.pid.clone(),
                variant: Some("chip".to_string()),
                size: Some("sm".to_string()),
                pressed: active_tab == sp.pid,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: sp.is_done.then_some(Tone::Ok),
                action: tab_switch_action(&sp.pid),
            })
            .collect();
        qtabs_children.push(UiNode::Button {
            key: Some(format!(
                "m6_qtab_sub:{qid}:{}",
                if all_done { "ready" } else { "wait" }
            )),
            label: "제출".to_string(),
            variant: Some("chip".to_string()),
            size: Some("sm".to_string()),
            pressed: active_tab == "__submit",
            disabled: false,
            write_gated: false,
            badge: None,
            tone: all_done.then_some(Tone::Ok),
            action: tab_switch_action("__submit"),
        });
        if let Some(d) = doc_opt {
            qtabs_children.push(doc_link_btn(&format!("m6_qdoc:{qid}"), d));
        }

        children.push(UiNode::Stack {
            key: Some(format!("m6_qtabs:{qid}")),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: qtabs_children,
        });

        if active_tab == "__submit" {
            // Review & single batch submit tab
            let mut parts_payload = Map::new();
            let mut part_texts_payload = Map::new();
            let mut kv_items = Vec::new();
            for sp in &specs {
                let summary = if let Some(ref ot) = sp.own_text {
                    part_texts_payload.insert(sp.pid.clone(), json!(ot));
                    if ot.starts_with("기타") {
                        ot.clone()
                    } else {
                        format!("기타 — {ot}")
                    }
                } else if let Some(c) = sp.picked_int {
                    parts_payload.insert(sp.pid.clone(), json!(c));
                    usize::try_from(c - 1)
                        .ok()
                        .and_then(|i| sp.opts.get(i).cloned())
                        .unwrap_or_else(|| format!("{c}번"))
                } else {
                    String::new()
                };
                let ok = !summary.is_empty();
                kv_items.push(super::KvItem {
                    label: sp.pid.clone(),
                    value: keyed_text(
                        if ok { "m6_rv_v:ok" } else { "m6_rv_v:miss" },
                        if ok { summary } else { "아직 안 고름".to_string() },
                        Some(if ok { Tone::Default } else { Tone::Warn }),
                    ),
                });
            }
            children.push(UiNode::Kv {
                key: Some(format!("m6_rv:{qid}")),
                items: kv_items,
            });
            let hint_txt = if all_done {
                "모두 골랐습니다 · 한 번에 보냅니다".to_string()
            } else {
                format!("{done_cnt} / {} 고름", specs.len())
            };
            children.push(UiNode::Stack {
                key: Some("m6_qa".to_string()),
                dir: "h".to_string(),
                gap: Some("sm".to_string()),
                wrap: false,
                align: Some("center".to_string()),
                justify: Some("between".to_string()),
                pad: None,
                tone: None,
                indent: None,
                children: vec![
                    keyed_text("m6_qa_hint", hint_txt, Some(Tone::Muted)),
                    UiNode::Button {
                        key: Some(format!("m6_qsend:{qid}")),
                        label: "제출".to_string(),
                        variant: Some("primary".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: !ctx.can_write || !all_done,
                        write_gated: true,
                        badge: None,
                        tone: None,
                        action: act_server(
                            "answer_question",
                            json!({
                                "id": qid,
                                "parts": Value::Object(parts_payload),
                                "part_texts": Value::Object(part_texts_payload)
                            }),
                            vec![],
                            None,
                        ),
                    },
                ],
            });
        } else if let Some((cur_idx, sp)) = specs.iter().enumerate().find(|(_, s)| s.pid == active_tab) {
            let prompt = if !sp.text.trim().is_empty() {
                sp.text.clone()
            } else {
                item.text.clone()
            };
            children.push(keyed_text("m6_qt", prompt, None));

            // Next unanswered part after picking this one (or __submit if all done)
            let next_tab = specs
                .iter()
                .enumerate()
                .skip(cur_idx + 1)
                .find(|(_, s)| !s.is_done)
                .or_else(|| specs.iter().enumerate().take(cur_idx).find(|(_, s)| !s.is_done))
                .map(|(_, s)| s.pid.clone())
                .unwrap_or_else(|| "__submit".to_string());

            let pick_key = format!("qpick:{qid}:{}", sp.pid);
            let own_val_key = format!("qown:{qid}:{}", sp.pid);
            let own_open_key = format!("qown_open:{qid}:{}", sp.pid);
            let own_open = sp.empty_own_attempt || ctx.bool_val(&own_open_key, false);

            let mut opt_btns: Vec<UiNode> = sp
                .opts
                .iter()
                .enumerate()
                .map(|(oi, lbl)| {
                    let n = (oi + 1) as i64;
                    UiNode::Button {
                        key: Some(format!("m6_opt:{n}")),
                        label: lbl.clone(),
                        variant: Some("chip".to_string()),
                        size: Some("md".to_string()),
                        pressed: sp.picked_int == Some(n),
                        disabled: false,
                        write_gated: false,
                        badge: (sp.rec == Some(n)).then(|| "권장".to_string()),
                        tone: (sp.rec == Some(n)).then_some(Tone::Accent),
                        action: act_set_many(
                            &[
                                (&pick_key, json!(n)),
                                (&own_open_key, json!(false)),
                                (&tab_key, json!(next_tab)),
                            ],
                            None,
                        ),
                    }
                })
                .collect();

            let own_num = sp.opts.len() + 1;
            let own_label = match sp.own_text.as_deref() {
                Some(ot) => format!("직접 입력: {}", truncate(ot, 36)),
                None => "직접 입력…".to_string(),
            };
            let own_toggle_action = if own_open && sp.empty_own_attempt {
                act_set_many(&[(&own_open_key, json!(false)), (&pick_key, Value::Null)], None)
            } else {
                act_set(&own_open_key, json!(!own_open))
            };
            opt_btns.push(UiNode::Button {
                key: Some(format!("m6_opt_own:{own_num}")),
                label: own_label,
                variant: Some("chip".to_string()),
                size: Some("md".to_string()),
                pressed: sp.own_text.is_some() || own_open,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: own_toggle_action,
            });

            children.push(UiNode::Stack {
                key: Some("m6_opts".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: None,
                children: opt_btns,
            });

            if own_open {
                let p_txt_key = format!("q_ptxt_{qid}_{}", sp.pid);
                children.push(UiNode::Textarea {
                    key: p_txt_key.clone(),
                    label: None,
                    value: sp.own_text.clone().unwrap_or_default(),
                    placeholder: Some("원하는 답을 적고 Enter".to_string()),
                    rows: Some(2),
                    mono: false,
                    disabled: false,
                });
                children.push(UiNode::Stack {
                    key: Some("m6_qa".to_string()),
                    dir: "h".to_string(),
                    gap: Some("xs".to_string()),
                    wrap: false,
                    align: Some("center".to_string()),
                    justify: Some("end".to_string()),
                    pad: None,
                    tone: None,
                    indent: None,
                    children: vec![UiNode::Button {
                        key: Some(format!("m6_own_ok:{qid}:{}", sp.pid)),
                        label: "선택 적용".to_string(),
                        variant: Some("primary".to_string()),
                        size: Some("sm".to_string()),
                        pressed: false,
                        disabled: false,
                        write_gated: false,
                        badge: None,
                        tone: None,
                        action: act_set_many(
                            &[
                                (&pick_key, json!("own")),
                                (&own_val_key, json!(format!("$input:{p_txt_key}"))),
                                (&own_open_key, json!(false)),
                                (&tab_key, json!(next_tab)),
                            ],
                            None,
                        ),
                    }],
                });
            }
        }
    } else {
        // Single question: click option -> immediate answer_question; last option -> 직접 입력…
        if let Some(d) = doc_opt {
            header_extra.push(doc_link_btn(&format!("m6_qdoc:{qid}"), d));
        }
        children.push(keyed_text("m6_qt", item.text.clone(), None));

        let opts = extract_opt_labels(item.opts.as_ref());
        let own_open_key = format!("qown_open:{qid}");
        let own_open = ctx.bool_val(&own_open_key, opts.is_empty());

        let mut opt_btns: Vec<UiNode> = opts
            .iter()
            .enumerate()
            .map(|(idx, lbl)| {
                let n = (idx + 1) as i64;
                UiNode::Button {
                    key: Some(format!("m6_opt:{n}")),
                    label: lbl.clone(),
                    variant: Some("chip".to_string()),
                    size: Some("md".to_string()),
                    pressed: false,
                    disabled: !ctx.can_write,
                    write_gated: true,
                    badge: (item.rec == Some(n)).then(|| "권장".to_string()),
                    tone: (item.rec == Some(n)).then_some(Tone::Accent),
                    action: act_server(
                        "answer_question",
                        json!({ "id": qid, "choice": n }),
                        vec![],
                        None,
                    ),
                }
            })
            .collect();

        let own_num = opts.len() + 1;
        opt_btns.push(UiNode::Button {
            key: Some(format!("m6_opt_own:{own_num}")),
            label: "직접 입력…".to_string(),
            variant: Some("chip".to_string()),
            size: Some("md".to_string()),
            pressed: own_open,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: None,
            action: act_set(&own_open_key, json!(!own_open)),
        });

        children.push(UiNode::Stack {
            key: Some("m6_opts".to_string()),
            dir: "v".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: opt_btns,
        });

        if own_open {
            let txt_key = format!("q_txt_{qid}");
            children.push(UiNode::Textarea {
                key: txt_key.clone(),
                label: None,
                value: String::new(),
                placeholder: Some("원하는 답을 적고 Enter".to_string()),
                rows: Some(2),
                mono: false,
                disabled: !ctx.can_write,
            });
            children.push(UiNode::Stack {
                key: Some("m6_qa".to_string()),
                dir: "h".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: Some("center".to_string()),
                justify: Some("end".to_string()),
                pad: None,
                tone: None,
                indent: None,
                children: vec![UiNode::Button {
                    key: Some(format!("m6_qsend_one:{qid}")),
                    label: "답 보내기".to_string(),
                    variant: Some("primary".to_string()),
                    size: Some("sm".to_string()),
                    pressed: false,
                    disabled: !ctx.can_write,
                    write_gated: true,
                    badge: None,
                    tone: None,
                    action: act_server(
                        "answer_question",
                        json!({ "id": qid, "custom_only": true }),
                        vec![txt_key],
                        None,
                    ),
                }],
            });
        }
    }

    UiNode::Card {
        key: Some(format!("m6_qc:{qid}")),
        title: Some(format!("Q{qid}")),
        subtitle,
        badge: Some(wait_label),
        badge_tone: Some(wait_tone),
        tone: None,
        header_extra,
        children,
    }
}

// =========================================================================
// 관계 tab (agents / rel) — MOCK-006 v3 (1-row health strip + logos + 2-line + auto-reap)
// =========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum M6AgentKind {
    Err,
    Ask,
    Stl,
    Run,
    Fin,
    Idle,
}

impl M6AgentKind {
    fn is_att(self) -> bool {
        matches!(self, Self::Err | Self::Ask | Self::Stl)
    }

    fn row_cls(self) -> &'static str {
        match self {
            Self::Err | Self::Ask => "att",
            Self::Stl => "att_warn",
            Self::Run => "run",
            Self::Fin => "fin",
            Self::Idle => "idle",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::Err | Self::Ask => Tone::Bad,
            Self::Stl | Self::Run => Tone::Warn,
            Self::Fin | Self::Idle => Tone::Muted,
        }
    }
}

#[derive(Debug, Clone)]
struct AgentViewInfo {
    kind: M6AgentKind,
    status_pill: String,
    line2: String,
    job_label: String,
    meta_line: String,
    prog_code: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LocKey {
    host_id: String,
    workspace: String,
    worktree: String,
}

#[derive(Debug, Clone)]
struct AgentLoc {
    key: LocKey,
    host_label: String,
    host_glyph: &'static str,
    derived_from: Option<String>,
}

fn is_opaque_id(s: &str) -> bool {
    let t = s.trim();
    if t.len() >= 20 && t.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return true;
    }
    if let Some(rest) = t.strip_prefix("sp")
        && rest.len() >= 16
        && rest.chars().all(|c| c.is_ascii_hexdigit())
    {
        return true;
    }
    false
}

fn clean_path_tail(raw: &str) -> (String, Option<String>) {
    let norm = raw.replace('\\', "/");
    let norm = norm.trim_end_matches('/');
    if norm.is_empty() || norm == "~" {
        return (String::new(), None);
    }
    if let Some((before, after)) = norm.split_once("/worktrees/") {
        let ws = before
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let wt = after
            .split('/')
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        return (ws, (!wt.is_empty()).then_some(wt));
    }
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() <= 2
        && segs
            .first()
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "users" | "home"))
    {
        return (String::new(), None);
    }
    if segs.len() == 3
        && segs[0].ends_with(':')
        && matches!(segs[1].to_ascii_lowercase().as_str(), "users" | "home")
    {
        return (String::new(), None);
    }
    let tail = segs.last().copied().unwrap_or("");
    if tail.is_empty() || tail == "~" || tail.len() > 36 {
        (String::new(), None)
    } else {
        (tail.to_string(), None)
    }
}

fn extract_agent_loc(a: &RuntimeAgent) -> AgentLoc {
    let meta = a.meta.as_ref().and_then(Value::as_object);
    let addr = a
        .address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| short_agent(Some(&a.uri)));

    let (host_id, host_label, host_glyph) = if let Some(hval) = meta.and_then(|m| m.get("host")) {
        if let Some(obj) = hval.as_object() {
            let id = obj
                .get("id")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("local")
                .trim()
                .to_string();
            let label = obj
                .get("label")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if id.eq_ignore_ascii_case("local") {
                        "This computer".to_string()
                    } else {
                        id.clone()
                    }
                });
            let is_remote = obj
                .get("kind")
                .and_then(Value::as_str)
                .map(|k| !k.eq_ignore_ascii_case("local"))
                .unwrap_or(!id.eq_ignore_ascii_case("local"));
            (id, label, if is_remote { "▤" } else { "▭" })
        } else if let Some(s) = hval.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let is_local =
                s.eq_ignore_ascii_case("local") || s.eq_ignore_ascii_case("this computer");
            (
                if is_local {
                    "local".to_string()
                } else {
                    s.to_string()
                },
                if is_local {
                    "This computer".to_string()
                } else {
                    s.to_string()
                },
                if is_local { "▭" } else { "▤" },
            )
        } else {
            ("local".to_string(), "This computer".to_string(), "▭")
        }
    } else if let Some((prefix, _)) = addr.split_once('/') {
        let p = prefix.trim();
        if p.is_empty() || p.eq_ignore_ascii_case("local") {
            ("local".to_string(), "This computer".to_string(), "▭")
        } else {
            (p.to_string(), p.to_string(), "▤")
        }
    } else {
        ("local".to_string(), "This computer".to_string(), "▭")
    };

    let (proj_ws, proj_wt) = a
        .project
        .as_deref()
        .map(clean_path_tail)
        .unwrap_or_default();

    let mut workspace = String::new();
    if let Some(ws_val) = meta.and_then(|m| m.get("workspace")) {
        if let Some(s) = ws_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            workspace = s.to_string();
        } else if let Some(obj) = ws_val.as_object()
            && let Some(s) = obj
                .get("name")
                .or_else(|| obj.get("label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            workspace = s.to_string();
        }
    }
    if workspace.is_empty()
        && let Some(w) = meta
            .and_then(|m| m.get("where"))
            .and_then(Value::as_str)
            .and_then(|s| s.split('/').next())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "~" && s.len() <= 36)
    {
        workspace = w.to_string();
    }
    if workspace.is_empty()
        && let Some(sp) = meta
            .and_then(|m| m.get("space"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "~" && s.len() <= 36 && !is_opaque_id(s))
    {
        workspace = sp.to_string();
    }
    if workspace.is_empty() {
        workspace = proj_ws;
    }

    let mut worktree = String::new();
    let mut derived_from: Option<String> = None;
    if let Some(wt_val) = meta.and_then(|m| m.get("worktree")) {
        if let Some(obj) = wt_val.as_object() {
            if let Some(s) = obj
                .get("name")
                .or_else(|| obj.get("branch"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                worktree = s.to_string();
            }
            let linked = obj.get("linked").and_then(Value::as_bool).unwrap_or(false);
            let base = obj
                .get("base")
                .or_else(|| obj.get("from"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if linked || base.is_some() {
                derived_from = Some(base.unwrap_or_else(|| "main".to_string()));
            }
        } else if let Some(s) = wt_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            worktree = s.to_string();
        }
    }
    if worktree.is_empty()
        && let Some(wt) = proj_wt
    {
        worktree = wt;
        if derived_from.is_none() {
            derived_from = Some("main".to_string());
        }
    }
    if worktree.is_empty()
        && let Some(br) = meta
            .and_then(|m| m.get("branch"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != workspace)
    {
        worktree = br.to_string();
    }

    AgentLoc {
        key: LocKey {
            host_id,
            workspace,
            worktree,
        },
        host_label,
        host_glyph,
        derived_from,
    }
}

fn format_relative_loc_title(loc: &AgentLoc, parent_loc: Option<&LocKey>) -> String {
    let mut segs: Vec<String> = Vec::new();
    let host_changed = parent_loc.is_none_or(|p| p.host_id != loc.key.host_id);
    let ws_changed = host_changed || parent_loc.is_none_or(|p| p.workspace != loc.key.workspace);

    if host_changed {
        segs.push(format!("{} {}", loc.host_glyph, loc.host_label));
    }
    if ws_changed && !loc.key.workspace.is_empty() {
        segs.push(format!("▪ {}", loc.key.workspace));
    }
    if !loc.key.worktree.is_empty() {
        segs.push(loc.key.worktree.clone());
    }
    if segs.is_empty() {
        format!("{} {}", loc.host_glyph, loc.host_label)
    } else {
        segs.join(" › ")
    }
}

fn prog_code_for(a: &RuntimeAgent) -> &'static str {
    let p = a
        .program
        .as_deref()
        .or(a.model.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    if p.contains("claude") || p.contains("opus") || p.contains("sonnet") || p.contains("haiku") {
        "claude"
    } else if p.contains("codex") || p.contains("gpt") {
        "codex"
    } else if p.contains("grok") {
        "grok"
    } else if p.contains("gemini") {
        "gemini"
    } else {
        "other"
    }
}

fn agent_display_name(code: &str, raw: Option<&str>) -> String {
    match code {
        "claude" => "Claude Code".to_string(),
        "codex" => "Codex".to_string(),
        "grok" => "Grok".to_string(),
        _ => raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("—")
            .to_string(),
    }
}

const EFFORT_SUFFIXES: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Split `-low|-medium|-high|-xhigh|-max` off a model id: `(base, Some(effort))`.
fn split_effort_suffix(model: &str) -> (&str, Option<&str>) {
    for e in EFFORT_SUFFIXES {
        if let Some(base) = model.strip_suffix(e).and_then(|b| b.strip_suffix('-')) {
            return (base, Some(e));
        }
    }
    (model, None)
}

fn title_word(w: &str) -> String {
    let mut c = w.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn model_display_name(raw: Option<&str>) -> String {
    let Some(m) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "—".to_string();
    };
    let low = m.to_ascii_lowercase();
    let (base, _) = split_effort_suffix(&low);
    let base = base.strip_prefix("claude-").unwrap_or(base);
    let parts: Vec<&str> = base.split('-').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        ["opus" | "sonnet" | "haiku" | "fable", rest @ ..] => {
            let ver: Vec<&str> = rest
                .iter()
                .take_while(|p| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit()))
                .copied()
                .collect();
            if ver.len() == rest.len() {
                let name = title_word(parts[0]);
                if ver.is_empty() {
                    name
                } else {
                    format!("{name} {}", ver.join("."))
                }
            } else {
                m.to_string()
            }
        }
        ["gemini", rest @ ..] if !rest.is_empty() => {
            format!("Gemini {}", rest.iter().map(|w| title_word(w)).collect::<Vec<_>>().join(" "))
        }
        ["gpt", ver, rest @ ..] => {
            let tail: Vec<String> = rest.iter().map(|w| title_word(w)).collect();
            if tail.is_empty() {
                format!("GPT-{ver}")
            } else {
                format!("GPT-{ver} {}", tail.join(" "))
            }
        }
        _ => m.to_string(),
    }
}

fn effort_display_name(effort: Option<&str>, model: Option<&str>) -> String {
    effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            model
                .map(str::trim)
                .and_then(|m| split_effort_suffix(m).1)
        })
        .unwrap_or("—")
        .to_string()
}

/// Job badge text for the node card (MOCK-008 D3). Differs from `agent_role_kr`, which the 이슈 tab uses.
fn agent_job_badge(role: &str) -> String {
    match role.trim().to_ascii_lowercase().as_str() {
        "root" | "중앙" => "루트".to_string(),
        "lead" | "총괄" => "총괄".to_string(),
        "planner" => "기획".to_string(),
        "designer" => "디자인".to_string(),
        "reviewer" => "리뷰".to_string(),
        "inquiry-resolver" => "문의".to_string(),
        "worker-easy" => "워커 초급".to_string(),
        "worker-mid" => "워커 중급".to_string(),
        "worker-high" => "워커 상급".to_string(),
        "worker" => "워커".to_string(),
        _ => role.trim().to_string(),
    }
}

fn runtime_display_name(rt: &str) -> String {
    match rt {
        "herdr" => "Herdr".to_string(),
        "paseo" => "Paseo".to_string(),
        other => title_word(other),
    }
}

fn runtime_color(rt: &str) -> &'static str {
    match rt {
        "herdr" => "#62bdec",
        "paseo" => "#bba2f5",
        _ => "#b3b8c0",
    }
}

fn runtime_rank(rt: &str) -> u8 {
    match rt {
        "herdr" => 0,
        "paseo" => 1,
        _ => 2,
    }
}

struct RelTreeData<'a> {
    by_uri: HashMap<&'a str, &'a RuntimeAgent>,
    locs: HashMap<&'a str, AgentLoc>,
    infos: HashMap<&'a str, AgentViewInfo>,
    children_of: HashMap<&'a str, Vec<&'a str>>,
    matched: HashSet<&'a str>,
}

impl<'a> RelTreeData<'a> {
    fn count_subtree_nodes(&self, uris: &[&'a str]) -> usize {
        let mut stack: Vec<&'a str> = uris.to_vec();
        let mut seen: HashSet<&'a str> = HashSet::new();
        while let Some(u) = stack.pop() {
            if !seen.insert(u) {
                continue;
            }
            if let Some(kids) = self.children_of.get(u) {
                stack.extend(kids.iter().copied());
            }
        }
        seen.len()
    }

    fn render_agent_row(&self, uri: &'a str) -> UiNode {
        let a = self.by_uri[uri];
        let info = &self.infos[uri];
        let is_ancestor_only = !self.matched.contains(uri);
        let addr = a
            .address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| short_agent(Some(&a.uri)));

        let row_cls = if is_ancestor_only {
            "idle"
        } else {
            info.kind.row_cls()
        };

        UiNode::Button {
            key: Some(format!("m6_ag:{row_cls}:{}:{uri}", info.prog_code)),
            label: format!(
                "{}\n{}\n{}",
                if info.job_label.is_empty() {
                    addr
                } else {
                    format!("{addr}\t{}", info.job_label)
                },
                info.line2,
                info.meta_line
            ),
            variant: Some("agent_row".to_string()),
            size: Some(if is_ancestor_only { "muted" } else { "md" }.to_string()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: Some(info.status_pill.clone()),
            tone: Some(if is_ancestor_only {
                Tone::Muted
            } else {
                info.kind.tone()
            }),
            action: act_client("focus_agent", json!({ "uri": a.uri })),
        }
    }

    fn render_node_with_children(
        &self,
        ctx: &UiContext,
        uri: &'a str,
        current_loc: &LocKey,
        depth: u8,
    ) -> UiNode {
        let mut items = vec![self.render_agent_row(uri)];
        if let Some(kids) = self.children_of.get(uri)
            && !kids.is_empty()
        {
            let kid_nodes =
                self.render_siblings(ctx, kids, Some(uri), Some(current_loc), depth + 1);
            items.push(UiNode::Stack {
                key: Some("m6_kids".to_string()),
                dir: "v".to_string(),
                gap: Some("xs".to_string()),
                wrap: false,
                align: None,
                justify: None,
                pad: None,
                tone: None,
                indent: Some(1),
                children: kid_nodes,
            });
        }
        vstack("xs", items)
    }

    fn render_siblings(
        &self,
        ctx: &UiContext,
        siblings: &[&'a str],
        parent_uri: Option<&'a str>,
        parent_loc: Option<&LocKey>,
        depth: u8,
    ) -> Vec<UiNode> {
        let mut out: Vec<UiNode> = Vec::new();
        let mut same_loc_uris: Vec<&'a str> = Vec::new();
        let mut box_order: Vec<LocKey> = Vec::new();
        let mut box_groups: HashMap<LocKey, Vec<&'a str>> = HashMap::new();

        for &u in siblings {
            let loc = &self.locs[u];
            if parent_loc.is_some_and(|p| *p == loc.key) {
                same_loc_uris.push(u);
            } else {
                if !box_groups.contains_key(&loc.key) {
                    box_order.push(loc.key.clone());
                }
                box_groups.entry(loc.key.clone()).or_default().push(u);
            }
        }

        for u in same_loc_uris {
            let loc_key = &self.locs[u].key;
            out.push(self.render_node_with_children(ctx, u, loc_key, depth));
        }

        let parent_key = parent_uri.unwrap_or("root");
        for loc_key in box_order {
            let group_uris = &box_groups[&loc_key];
            let sample_loc = &self.locs[group_uris[0]];
            let title = format_relative_loc_title(sample_loc, parent_loc);
            let total_n = self.count_subtree_nodes(group_uris);

            let mut hextra: Vec<UiNode> = Vec::new();
            if let Some(ref base) = sample_loc.derived_from {
                hextra.push(badge_node("워크트리", Some(Tone::Warn), false));
                hextra.push(text_node(
                    format!("{base} 에서 파생"),
                    Some("muted"),
                    Some(Tone::Muted),
                ));
            }

            let box_prefix = if sample_loc.derived_from.is_some() {
                "locbox_wt"
            } else {
                "locbox"
            };
            let box_state_key = format!(
                "{box_prefix}:{parent_key}:{depth}:{}:{}:{}",
                loc_key.host_id, loc_key.workspace, loc_key.worktree
            );
            let is_open = ctx.bool_val(&box_state_key, true);
            let children = if is_open {
                group_uris
                    .iter()
                    .map(|&u| self.render_node_with_children(ctx, u, &loc_key, depth))
                    .collect()
            } else {
                vec![]
            };

            let has_att = group_uris
                .iter()
                .any(|u| self.infos.get(u).is_some_and(|i| i.kind.is_att()));
            let box_tone = if has_att {
                Some(Tone::Bad)
            } else if sample_loc.derived_from.is_some() {
                Some(Tone::Warn)
            } else {
                None
            };

            out.push(UiNode::Collapsible {
                key: Some(box_state_key.clone()),
                title,
                subtitle: None,
                open: is_open,
                tone: box_tone,
                badge: Some(format!("{total_n}명")),
                badge_tone: Some(Tone::Muted),
                color: None,
                header_extra: hextra,
                summary: vec![],
                on_toggle: act_set(&box_state_key, json!(!is_open)),
                children,
            });
        }

        out
    }
}

pub(crate) fn build_agents_tab(
    ctx: &UiContext,
    cross: &CrossViewResponse,
    tr: &TrackingOverview,
    all_questions: &[Question],
) -> UiNode {
    let agent_state = ctx.str_val("agent_state", "all");
    let agent_env = ctx.str_val("agent_env", "all");

    // Environment chips (MOCK-008 D2): one per runtime that holds agents, plus the selected one.
    let mut env_counts: Vec<(&str, usize)> = cross
        .agents_by_runtime
        .iter()
        .filter(|(rt, v)| !v.is_empty() || rt.as_str() == agent_env)
        .map(|(rt, v)| (rt.as_str(), v.len()))
        .collect();
    env_counts.sort_by(|a, b| runtime_rank(a.0).cmp(&runtime_rank(b.0)).then(a.0.cmp(b.0)));
    let total_agents: usize = cross.agents_by_runtime.values().map(Vec::len).sum();

    let mut rt_of: HashMap<&str, &str> = HashMap::new();
    let all_agents: Vec<&RuntimeAgent> = cross
        .agents_by_runtime
        .iter()
        .filter(|(rt, _)| agent_env == "all" || rt.as_str() == agent_env)
        .flat_map(|(rt, v)| {
            v.iter().map(move |a| (rt.as_str(), a))
        })
        .map(|(rt, a)| {
            rt_of.insert(a.uri.as_str(), rt);
            a
        })
        .collect();

    let mut by_uri: HashMap<&str, &RuntimeAgent> = HashMap::new();
    let mut addr_to_uri: HashMap<String, &str> = HashMap::new();
    let mut locs: HashMap<&str, AgentLoc> = HashMap::new();

    for &a in &all_agents {
        by_uri.insert(a.uri.as_str(), a);
        addr_to_uri.insert(short_agent(Some(&a.uri)), a.uri.as_str());
        if let Some(ref addr) = a.address
            && !addr.is_empty()
        {
            addr_to_uri.insert(addr.clone(), a.uri.as_str());
        }
        locs.insert(a.uri.as_str(), extract_agent_loc(a));
    }

    let resolve_agent_uri = |raw: &str| -> Option<&str> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        by_uri
            .get(trimmed)
            .map(|a| a.uri.as_str())
            .or_else(|| addr_to_uri.get(&short_agent(Some(trimmed))).copied())
    };

    // Map active TODOs & latest done TODO per agent from tracking
    let mut active_todos: HashMap<&str, Vec<(i64, &Todo)>> = HashMap::new();
    let mut last_done_todo: HashMap<&str, (i64, &Todo, i64)> = HashMap::new();
    for iss in &tr.issues {
        if iss.status == "open" {
            for t in &iss.working {
                if let Some(ref ag) = t.agent
                    && let Some(u) = resolve_agent_uri(ag)
                {
                    active_todos.entry(u).or_default().push((iss.id, t));
                }
            }
        }
        for t in &iss.done {
            if let Some(ref ag) = t.agent
                && let Some(u) = resolve_agent_uri(ag)
            {
                let ts = ts_ms(Some(t.updated.as_str()));
                last_done_todo
                    .entry(u)
                    .and_modify(|e| {
                        if ts > e.2 {
                            *e = (iss.id, t, ts);
                        }
                    })
                    .or_insert((iss.id, t, ts));
            }
        }
    }

    // Map open questions per agent
    let mut open_q_by_agent: HashMap<&str, &Question> = HashMap::new();
    for q in all_questions {
        if q.status == "open"
            && let Some(ref from_uri) = q.from
            && let Some(u) = resolve_agent_uri(from_uri)
        {
            open_q_by_agent.entry(u).or_insert(q);
        }
    }

    // Resolve parent_uri
    let mut parent_of: HashMap<&str, Option<&str>> = HashMap::new();
    let mut has_children: HashSet<&str> = HashSet::new();
    for &a in &all_agents {
        let resolved = a
            .parent_uri
            .as_deref()
            .and_then(resolve_agent_uri)
            .filter(|&u| u != a.uri.as_str());
        if let Some(p) = resolved {
            has_children.insert(p);
        }
        parent_of.insert(a.uri.as_str(), resolved);
    }

    // Compute MOCK-006 v3 state pill + 2-line task text per agent
    let mut infos: HashMap<&str, AgentViewInfo> = HashMap::new();
    for &a in &all_agents {
        let u = a.uri.as_str();
        let prog_code = prog_code_for(a);
        let eff_role = effective_agent_role(a);
        let eff_role_low = eff_role.unwrap_or("").to_ascii_lowercase();
        let is_root = eff_role_low == "root"
            || (parent_of.get(u).copied().flatten().is_none() && has_children.contains(u));
        let is_permanent = is_permanent_agent(a) || is_root;
        let tab_name = a
            .meta
            .as_ref()
            .and_then(|m| m.get("tabName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let raw_st = a
            .status
            .as_deref()
            .or_else(|| {
                a.meta
                    .as_ref()
                    .and_then(|m| m.get("state"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("idle")
            .trim()
            .to_ascii_lowercase();

        let todos = active_todos.get(u).map(Vec::as_slice).unwrap_or(&[]);
        let best_todo = todos.iter().min_by_key(|(_, t)| match t.liveness {
            Some(TodoLiveness::Errored) => 0u8,
            Some(TodoLiveness::Stalled) => 2,
            Some(TodoLiveness::WaitingHuman) => 3,
            _ if t.state == "ask" => 3,
            _ => 5,
        });

        // Root-raised questions carry no agent `from`: link them through the todo or issue.
        let open_q = open_q_by_agent.get(u).copied().or_else(|| {
            let (iss_id, t) = best_todo?;
            let waits = t.state == "ask" || t.liveness == Some(TodoLiveness::WaitingHuman);
            let mut open = all_questions
                .iter()
                .filter(|q| q.status == "open" && q.issue == Some(*iss_id));
            open.clone()
                .find(|q| q.todo == Some(t.n))
                .or_else(|| if waits { open.next() } else { None })
        });

        let is_err = matches!(raw_st.as_str(), "error" | "errored" | "failed" | "crashed")
            || best_todo.is_some_and(|(_, t)| t.liveness == Some(TodoLiveness::Errored));
        let is_ask = open_q.is_some()
            || matches!(raw_st.as_str(), "blocked" | "waiting" | "ask")
            || best_todo.is_some_and(|(_, t)| {
                t.state == "ask" || t.liveness == Some(TodoLiveness::WaitingHuman)
            });
        let is_stl =
            best_todo.is_some_and(|(_, t)| t.liveness == Some(TodoLiveness::Stalled));
        let is_working = !todos.is_empty()
            || matches!(raw_st.as_str(), "active" | "working" | "running" | "busy");

        let ref_ts = best_todo
            .and_then(|(_, t)| {
                t.last_heartbeat
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!t.updated.is_empty()).then_some(t.updated.as_str()))
            })
            .or(a.seen_at.as_deref())
            .or(Some(a.updated_at.as_str()));
        let dur_s = fmt_dur_short(age_secs(ref_ts));

        let is_root_node = eff_role_low == "root" || is_root;
        let (kind, status_pill, line2) = if is_err {
            let task = best_todo
                .map(|(iss_id, t)| format!("#{iss_id} {}", truncate(t.text.trim(), 34)))
                .unwrap_or_else(|| "오류 발생".to_string());
            (M6AgentKind::Err, "오류".to_string(), task)
        } else if is_ask {
            let q_dur = open_q
                .map(|q| fmt_dur_short(age_secs(Some(&q.created))))
                .unwrap_or_else(|| dur_s.clone());
            let task = if let Some(q) = open_q {
                let iss_s = q.issue.map(|n| format!("#{n} ")).unwrap_or_default();
                format!("Q{} · {iss_s}{}", q.id, truncate(q.text.trim(), 28))
            } else if let Some((iss_id, t)) = best_todo {
                format!("#{iss_id} {}", truncate(t.text.trim(), 34))
            } else {
                "터미널 확인 필요".to_string()
            };
            // Open question -> waits for an answer; else a terminal permission/block prompt.
            let ask_word = if open_q.is_some() { "답 기다림" } else { "터미널 확인" };
            let ask_pill = if q_dur == "방금" {
                ask_word.to_string()
            } else {
                format!("{ask_word} {q_dur}")
            };
            (M6AgentKind::Ask, ask_pill, task)
        } else if is_stl {
            let mins = (age_secs(ref_ts) / 60).max(1);
            let task = best_todo
                .map(|(iss_id, t)| format!("#{iss_id} {}", truncate(t.text.trim(), 34)))
                .unwrap_or_else(|| "새 소식 없음".to_string());
            (M6AgentKind::Stl, format!("{mins}분째 그대로"), task)
        } else if is_working {
            let task = if let Some((iss_id, t)) = best_todo {
                format!("#{iss_id} {}", truncate(t.text.trim(), 34))
            } else if is_root_node {
                "일을 나눠 맡김".to_string()
            } else if let Some(tn) = tab_name {
                truncate(tn, 38)
            } else {
                "작업 중".to_string()
            };
            let pill = if dur_s == "방금" {
                "작업 중".to_string()
            } else {
                format!("작업 중 {dur_s}")
            };
            (M6AgentKind::Run, pill, task)
        } else if !is_permanent {
            // Non-permanent worker with 0 open TODOs and idle/done -> auto-reaped after 90s
            let task = if let Some((iss_id, t, _)) = last_done_todo.get(u) {
                let sm = t
                    .summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&t.text);
                format!("#{iss_id} {} 끝냄", truncate(sm.trim(), 32))
            } else {
                "할 일 끝냄".to_string()
            };
            (M6AgentKind::Fin, "끝남 · 곧 닫힘".to_string(), task)
        } else {
            let l2 = if is_root_node && eff_role_low != "lead" {
                "일을 나눠 맡김".to_string()
            } else if eff_role_low == "lead" {
                tab_name
                    .map(|tn| truncate(tn, 38))
                    .unwrap_or_else(|| "상주".to_string())
            } else {
                "상주".to_string()
            };
            (M6AgentKind::Idle, "대기".to_string(), l2)
        };

        let job_label = if is_root_node && eff_role_low != "lead" {
            "루트".to_string()
        } else {
            eff_role.map(agent_job_badge).unwrap_or_default()
        };
        let meta_line = format!(
            "{} · {} · 추론 {}",
            agent_display_name(prog_code, a.program.as_deref()),
            model_display_name(a.model.as_deref()),
            effort_display_name(a.effort.as_deref(), a.model.as_deref()),
        );

        infos.insert(
            u,
            AgentViewInfo {
                kind,
                status_pill,
                line2,
                job_label,
                meta_line,
                prog_code,
            },
        );
    }

    let cnt_att = all_agents
        .iter()
        .filter(|a| infos[a.uri.as_str()].kind.is_att())
        .count();
    let cnt_run = all_agents
        .iter()
        .filter(|a| infos[a.uri.as_str()].kind == M6AgentKind::Run)
        .count();
    let cnt_fin = all_agents
        .iter()
        .filter(|a| infos[a.uri.as_str()].kind == M6AgentKind::Fin)
        .count();

    let matched: HashSet<&str> = all_agents
        .iter()
        .filter(|a| match agent_state.as_str() {
            "att" => infos[a.uri.as_str()].kind.is_att(),
            "run" => infos[a.uri.as_str()].kind == M6AgentKind::Run,
            _ => true,
        })
        .map(|a| a.uri.as_str())
        .collect();

    // Preserve ancestors of matched nodes so hierarchy never breaks
    let mut visible: HashSet<&str> = matched.clone();
    for &u in &matched {
        let mut cur = parent_of.get(u).copied().flatten();
        let mut hops = 0u8;
        while let Some(p) = cur {
            if hops >= 12 || !visible.insert(p) {
                break;
            }
            cur = parent_of.get(p).copied().flatten();
            hops += 1;
        }
    }

    let mut children_of: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut roots: Vec<&str> = Vec::new();
    for &u in &visible {
        match parent_of.get(u).copied().flatten() {
            Some(p) if visible.contains(p) => {
                children_of.entry(p).or_default().push(u);
            }
            _ => roots.push(u),
        }
    }
    let sort_rank = |k: M6AgentKind| -> u8 {
        match k {
            M6AgentKind::Err => 0,
            M6AgentKind::Ask => 1,
            M6AgentKind::Stl => 2,
            M6AgentKind::Run => 3,
            M6AgentKind::Idle => 4,
            M6AgentKind::Fin => 5,
        }
    };
    let sort_uris = |list: &mut Vec<&str>| {
        list.sort_by(|&a, &b| {
            sort_rank(infos[a].kind)
                .cmp(&sort_rank(infos[b].kind))
                .then_with(|| a.cmp(b))
        });
    };
    sort_uris(&mut roots);
    for list in children_of.values_mut() {
        sort_uris(list);
    }

    // 1-row 30px health strip (no 3-row toolbar, no 유휴 정리 button)
    let mut health_items = vec![
        UiNode::Button {
            key: Some("m6_agf:att".to_string()),
            label: "확인 필요".to_string(),
            variant: Some("pill".to_string()),
            size: Some("sm".to_string()),
            pressed: agent_state == "att",
            disabled: false,
            write_gated: false,
            badge: Some(cnt_att.to_string()),
            tone: Some(Tone::Bad),
            action: act_set(
                "agent_state",
                json!(if agent_state == "att" { "all" } else { "att" }),
            ),
        },
        UiNode::Button {
            key: Some("m6_agf:run".to_string()),
            label: "작업".to_string(),
            variant: Some("pill".to_string()),
            size: Some("sm".to_string()),
            pressed: agent_state == "run",
            disabled: false,
            write_gated: false,
            badge: Some(cnt_run.to_string()),
            tone: Some(Tone::Warn),
            action: act_set(
                "agent_state",
                json!(if agent_state == "run" { "all" } else { "run" }),
            ),
        },
    ];
    if cnt_fin > 0 {
        health_items.push(UiNode::Badge {
            key: Some("m6_ag_fin_pill".to_string()),
            label: format!("끝남 {cnt_fin} · 곧 닫힘"),
            tone: Some(Tone::Muted),
            dot: false,
            color: None,
            mono: false,
        });
    }

    let health_strip = UiNode::Stack {
        key: Some("m6_ag_health".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: health_items,
    };

    let env_chip = |value: &str, label: String, n: usize| UiNode::Button {
        key: Some(format!("m6_agenv:{value}")),
        label,
        variant: Some("pill".to_string()),
        size: Some("sm".to_string()),
        pressed: agent_env == value,
        disabled: false,
        write_gated: false,
        badge: Some(n.to_string()),
        tone: None,
        action: act_set("agent_env", json!(value)),
    };
    let mut env_items = vec![env_chip("all", "전체".to_string(), total_agents)];
    env_items.extend(
        env_counts
            .iter()
            .map(|&(rt, n)| env_chip(rt, runtime_display_name(rt), n)),
    );
    let env_strip = UiNode::Stack {
        key: Some("m6_ag_env".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: true,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: env_items,
    };
    let tools = UiNode::Stack {
        key: Some("m6_ag_tools".to_string()),
        dir: "v".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![health_strip, env_strip],
    };

    let tree_nodes = if roots.is_empty() {
        vec![keyed_text(
            "m6_empty",
            "표시할 에이전트가 없습니다.",
            Some(Tone::Muted),
        )]
    } else {
        let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
        for &(rt, _) in &env_counts {
            let rs: Vec<&str> = roots
                .iter()
                .copied()
                .filter(|u| rt_of.get(u) == Some(&rt))
                .collect();
            if !rs.is_empty() {
                groups.push((rt, rs));
            }
        }
        let data = RelTreeData {
            by_uri,
            locs,
            infos,
            children_of,
            matched,
        };
        let sections: Vec<UiNode> = groups
            .iter()
            .map(|(rt, rs)| {
                let key = format!("envsec:{rt}");
                let is_open = ctx.bool_val(&key, true);
                let children = if is_open {
                    data.render_siblings(ctx, rs, None, None, 0)
                } else {
                    vec![]
                };
                UiNode::Collapsible {
                    key: Some(key.clone()),
                    title: "개발환경".to_string(),
                    subtitle: None,
                    open: is_open,
                    tone: None,
                    badge: Some(format!("{}명", data.count_subtree_nodes(rs))),
                    badge_tone: Some(Tone::Muted),
                    color: None,
                    header_extra: vec![UiNode::Badge {
                        key: Some(format!("m6_rt:{rt}")),
                        label: runtime_display_name(rt),
                        tone: None,
                        dot: false,
                        color: Some(runtime_color(rt).to_string()),
                        mono: false,
                    }],
                    summary: vec![],
                    on_toggle: act_set(&key, json!(!is_open)),
                    children,
                }
            })
            .collect();
        vec![UiNode::Stack {
            key: Some("m6_env_grid".to_string()),
            dir: "v".to_string(),
            gap: Some("sm".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: sections,
        }]
    };

    UiNode::Stack {
        key: Some("panel_agents".to_string()),
        dir: "v".to_string(),
        gap: Some("sm".to_string()),
        wrap: false,
        align: None,
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![tools, vstack("sm", tree_nodes)],
    }
}

// =========================================================================
// 문서 tab — unified list (1-line conclusion + 7-row fold; pending review belongs to 질문 tab)
// =========================================================================

fn doc_timestamp_str(d: &Doc) -> &str {
    if !d.updated.trim().is_empty() {
        &d.updated
    } else {
        &d.created
    }
}

fn doc_is_report(d: &Doc) -> bool {
    let k = d.kind.as_deref().unwrap_or("").trim().to_ascii_lowercase();
    if matches!(k.as_str(), "progress" | "report" | "rpt") {
        return true;
    }
    d.id.as_deref()
        .is_some_and(|id| id.trim().to_ascii_uppercase().starts_with("RPT-"))
}

fn doc_is_dec_or_mock(d: &Doc) -> bool {
    let k = d.kind.as_deref().unwrap_or("").trim().to_ascii_lowercase();
    if matches!(k.as_str(), "mockup" | "mock" | "decision" | "dec") {
        return true;
    }
    d.id.as_deref().is_some_and(|id| {
        let up = id.trim().to_ascii_uppercase();
        up.starts_with("MOCK-") || up.starts_with("DEC-")
    })
}

fn question_matches_doc(q: &Question, d: &Doc) -> bool {
    let Some(qdoc) = q.doc.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if !d.path.is_empty() && qdoc == d.path {
        return true;
    }
    let q_lbl = short_doc_label(qdoc);
    if let Some(ref did) = d.id
        && !did.trim().is_empty()
        && q_lbl.eq_ignore_ascii_case(did.trim())
    {
        return true;
    }
    !d.path.is_empty() && short_doc_label(&d.path).eq_ignore_ascii_case(&q_lbl)
}

fn doc_linked_issue_id(d: &Doc, qs: &[Question]) -> Option<i64> {
    if let Some(n) = d.extra.get("issue").and_then(Value::as_i64) {
        return Some(n);
    }
    if let Some(q) = qs.iter().find(|q| question_matches_doc(q, d) && q.issue.is_some()) {
        return q.issue;
    }
    // Check `#123` inside title
    if let Some(title) = d.title.as_deref() {
        for tok in title.split_whitespace() {
            if let Some(rest) = tok.strip_prefix('#') {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<i64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn doc_conclusion_line(
    d: &Doc,
    all_questions: &[Question],
    issues_by_id: &HashMap<i64, &IssueTracking>,
) -> (String, bool) {
    if doc_is_report(d) {
        // RPT: muted 1-line summary from linked issue's last done TODO summary (NO commit/test chips)
        if let Some(iss_id) = doc_linked_issue_id(d, all_questions)
            && let Some(iss) = issues_by_id.get(&iss_id)
        {
            for t in iss.done.iter().rev() {
                if let Some(ref sm) = t.summary
                    && !sm.trim().is_empty()
                {
                    return (format!("해결: {}", truncate(&collapse_single_line(sm), 84)), false);
                }
            }
            if let Some(last) = iss.done.last()
                && !last.text.trim().is_empty()
            {
                return (
                    format!("해결: {}", truncate(&collapse_single_line(&last.text), 84)),
                    false,
                );
            }
        }
        if let Some(sm) = d
            .extra
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return (format!("해결: {}", truncate(&collapse_single_line(sm), 84)), false);
        }
        if let Some(la) = d.last_answer.as_ref() {
            let txt = summarize_doc_last_answer(la);
            if !txt.is_empty() {
                return (format!("해결: {}", truncate(&txt, 84)), false);
            }
        }
        let fallback = d
            .project
            .as_deref()
            .map(clean_path_tail)
            .map(|(ws, _)| ws)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "보고서".to_string());
        return (fallback, false);
    }

    // MOCK / DEC: green conclusion line derived from linked answered questions or last_answer
    let mut picks: Vec<String> = Vec::new();
    for q in all_questions {
        if q.status != "open" && question_matches_doc(q, d) {
            let parts = extract_answer_parts(q);
            if !parts.is_empty() {
                for part in parts {
                    let lbl = clean_conclusion_fragment(&part.chosen);
                    if !lbl.is_empty() && !picks.contains(&lbl) {
                        picks.push(lbl);
                    }
                }
            } else if let Some(ref ans) = q.answer {
                let opts = extract_opt_labels(q.opts.as_ref());
                let raw_lbl = resolve_choice_label(ans, &opts);
                let (items, extra_notes) = extract_clean_conclusion_picks(&raw_lbl);
                let chosen = if !items.is_empty() { items } else { extra_notes };
                for lbl in chosen {
                    if !lbl.is_empty() && !picks.contains(&lbl) {
                        picks.push(lbl);
                    }
                }
            }
        }
    }

    let st = d.state.as_deref().unwrap_or("").trim();
    let prefix = if st.contains("승인") || st.to_ascii_lowercase().contains("approved") {
        "승인"
    } else {
        "확정"
    };

    if !picks.is_empty() {
        return (format!("{prefix}: {}", truncate(&picks.join(" · "), 84)), true);
    }
    if let Some(la) = d.last_answer.as_ref() {
        let txt = summarize_doc_last_answer(la);
        if !txt.is_empty() {
            return (format!("{prefix}: {}", truncate(&txt, 84)), true);
        }
    }

    let low = st.to_ascii_lowercase();
    if low.contains("final") || low.contains("approved") || low.contains("confirm") || st.contains("확정") || st.contains("승인") {
        let ver = d.version.filter(|&v| v > 0).map(|v| format!(" · v{v}")).unwrap_or_default();
        return (format!("{prefix}{ver}"), true);
    }
    let mut bits = Vec::new();
    if !st.is_empty() {
        bits.push(st.to_string());
    } else {
        bits.push("초안".to_string());
    }
    if let Some(v) = d.version
        && v > 0
    {
        bits.push(format!("v{v}"));
    }
    (bits.join(" · "), false)
}

fn render_m6_doc_row(
    d: &Doc,
    line2: &str,
    is_conc: bool,
) -> UiNode {
    let doc_ref = if !d.path.trim().is_empty() {
        d.path.clone()
    } else {
        d.id.clone().unwrap_or_default()
    };
    let doc_id = collapse_single_line(
        &d.id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| short_doc_label(&doc_ref)),
    );
    let title = collapse_single_line(
        d.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&doc_ref),
    );
    let clean_line2 = collapse_single_line(line2);
    let url = format!("/doc?p={}", pct_encode_query(&doc_ref));
    let mmdd = kst_mm_dd(doc_timestamp_str(d));

    UiNode::Button {
        key: Some(format!(
            "m6_dr:{}:{doc_ref}",
            if is_conc { "conc" } else { "plain" }
        )),
        label: format!("{doc_id}\t{title}\n{clean_line2}"),
        variant: Some("ghost".to_string()),
        size: Some("md".to_string()),
        pressed: false,
        disabled: false,
        write_gated: false,
        badge: mmdd,
        tone: is_conc.then_some(Tone::Ok),
        action: act_client(
            "open_url",
            json!({
                "url": url,
                "path": doc_ref,
                "doc_id": doc_id
            }),
        ),
    }
}

pub(crate) fn build_docs_tab(
    ctx: &UiContext,
    all_docs: &[Doc],
    all_questions: &[Question],
    tr: &TrackingOverview,
) -> UiNode {
    let doc_filter = ctx.str_val("doc_filter", "");
    let doc_search = ctx.str_val("doc_search", "");
    let q_low = doc_search.trim().to_ascii_lowercase();
    let drawer_open = ctx.bool_val("doc_drawer", false) || !q_low.is_empty();
    let fold_open = ctx.bool_val("doc_fold_open", false);

    let issues_by_id: HashMap<i64, &IssueTracking> = tr.issues.iter().map(|i| (i.id, i)).collect();

    let mut sorted_docs: Vec<&Doc> = all_docs.iter().collect();
    sorted_docs.sort_by(|a, b| {
        ts_ms(Some(doc_timestamp_str(b)))
            .cmp(&ts_ms(Some(doc_timestamp_str(a))))
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut docs: Vec<(&Doc, String, bool)> = Vec::new();

    for d in sorted_docs {
        // Filter docs by segmented filter (전체 / 결정 · 목업 / 보고)
        if doc_filter == "dec" && !doc_is_dec_or_mock(d) {
            continue;
        }
        if doc_filter == "rpt" && !doc_is_report(d) {
            continue;
        }

        let (line2, is_conc) = doc_conclusion_line(d, all_questions, &issues_by_id);
        if !q_low.is_empty() {
            let hay = format!(
                "{} {} {} {} {} {}",
                d.id.as_deref().unwrap_or(""),
                d.title.as_deref().unwrap_or(""),
                d.project.as_deref().unwrap_or(""),
                d.author.as_deref().unwrap_or(""),
                d.path,
                line2
            )
            .to_ascii_lowercase();
            if !hay.contains(&q_low) {
                continue;
            }
        }
        docs.push((d, line2, is_conc));
    }

    let mut panel_children: Vec<UiNode> = Vec::new();

    // 1. 1-row 30px toolbar: segmented (전체 / 결정 · 목업 / 보고) + ⌕ drawer button
    let dseg = UiNode::Stack {
        key: Some("m6_dseg".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![
            UiNode::Button {
                key: Some("m6_dk:all".to_string()),
                label: "전체".to_string(),
                variant: Some("seg".to_string()),
                size: Some("sm".to_string()),
                pressed: doc_filter.is_empty(),
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("doc_filter", json!("")),
            },
            UiNode::Button {
                key: Some("m6_dk:dec".to_string()),
                label: "결정 · 목업".to_string(),
                variant: Some("seg".to_string()),
                size: Some("sm".to_string()),
                pressed: doc_filter == "dec",
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("doc_filter", json!("dec")),
            },
            UiNode::Button {
                key: Some("m6_dk:rpt".to_string()),
                label: "보고".to_string(),
                variant: Some("seg".to_string()),
                size: Some("sm".to_string()),
                pressed: doc_filter == "rpt",
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("doc_filter", json!("rpt")),
            },
        ],
    };

    panel_children.push(UiNode::Stack {
        key: Some("m6_dtb".to_string()),
        dir: "h".to_string(),
        gap: Some("xs".to_string()),
        wrap: false,
        align: Some("center".to_string()),
        justify: None,
        pad: None,
        tone: None,
        indent: None,
        children: vec![
            dseg,
            UiNode::Button {
                key: Some("m6_doc_drawer_btn".to_string()),
                label: "⌕".to_string(),
                variant: Some("ghost".to_string()),
                size: Some("sm".to_string()),
                pressed: drawer_open,
                disabled: false,
                write_gated: false,
                badge: None,
                tone: None,
                action: act_set("doc_drawer", json!(!drawer_open)),
            },
        ],
    });

    if drawer_open {
        panel_children.push(UiNode::Stack {
            key: Some("m6_doc_drawer".to_string()),
            dir: "h".to_string(),
            gap: Some("xs".to_string()),
            wrap: true,
            align: Some("center".to_string()),
            justify: None,
            pad: Some("sm".to_string()),
            tone: None,
            indent: None,
            children: vec![UiNode::Input {
                key: "doc_search".to_string(),
                label: None,
                value: doc_search,
                placeholder: Some("문서 ID · 제목 · 결론 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("doc_search", json!("$value"))),
                on_submit: None,
            }],
        });
    }

    // 2. Document list + recent-7 fold when not searching
    if docs.is_empty() {
        let empty_msg = if !q_low.is_empty() || (!doc_filter.is_empty() && doc_filter != "all") {
            "조건에 맞는 문서가 없습니다."
        } else {
            "표시할 문서가 없습니다."
        };
        panel_children.push(keyed_text(
            "m6_empty",
            empty_msg,
            Some(Tone::Muted),
        ));
    } else {
        let should_fold = q_low.is_empty() && docs.len() > 7;
        let visible_slice = if should_fold {
            &docs[..7]
        } else {
            &docs[..]
        };

        panel_children.push(UiNode::Stack {
            key: Some("m6_dl".to_string()),
            dir: "v".to_string(),
            gap: Some("xs".to_string()),
            wrap: false,
            align: None,
            justify: None,
            pad: None,
            tone: None,
            indent: None,
            children: visible_slice
                .iter()
                .map(|(d, l2, conc)| render_m6_doc_row(d, l2, *conc))
                .collect(),
        });

        if should_fold {
            let older = &docs[7..];
            let older_rows = if fold_open {
                older
                    .iter()
                    .map(|(d, l2, conc)| render_m6_doc_row(d, l2, *conc))
                    .collect()
            } else {
                vec![]
            };
            panel_children.push(UiNode::Collapsible {
                key: Some("m6_doc_fold".to_string()),
                title: format!("이전 문서 {}건 더 보기", older.len()),
                subtitle: None,
                open: fold_open,
                tone: Some(Tone::Muted),
                badge: None,
                badge_tone: None,
                color: None,
                header_extra: vec![],
                summary: vec![],
                on_toggle: act_set("doc_fold_open", json!(!fold_open)),
                children: older_rows,
            });
        }
    }

    UiNode::Stack {
        key: Some("panel_docs".to_string()),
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

pub(crate) async fn build_events_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let ev_filter = ctx.str_val("ev_filter", "");
    let ev_search = ctx.str_val("ev_search", "");
    let ev_live = ctx.bool_val("ev_live", true);
    let q_low = ev_search.trim().to_ascii_lowercase();

    let all = state.db.list_events(80, None).await?;
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|ev| {
            let k = ev.kind.to_ascii_lowercase();
            if !ev_filter.is_empty() {
                if ev_filter == "policy" {
                    if !(k.starts_with("policy")
                        || k.starts_with("sync")
                        || k.starts_with("check_public")
                        || k.starts_with("local_config"))
                    {
                        return false;
                    }
                } else if !k.starts_with(&ev_filter) {
                    return false;
                }
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {}",
                ev.kind,
                ev.entity_type.as_deref().unwrap_or(""),
                ev.entity_id.as_deref().unwrap_or(""),
                ev.actor.as_deref().unwrap_or(""),
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    let count = filtered.len();
    let toolbar = vstack(
        "xs",
        vec![
            UiNode::Input {
                key: "ev_search".to_string(),
                label: None,
                value: ev_search,
                placeholder: Some("종류 · 대상 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("ev_search", json!("$value"))),
                on_submit: None,
            },
            hstack(
                "xs",
                true,
                vec![
                    filter_chip("전체", ev_filter.is_empty(), act_set("ev_filter", json!(""))),
                    filter_chip("에이전트", ev_filter == "agent", act_set("ev_filter", json!("agent"))),
                    filter_chip("TODO", ev_filter == "todo", act_set("ev_filter", json!("todo"))),
                    filter_chip("훅", ev_filter == "hook", act_set("ev_filter", json!("hook"))),
                    filter_chip("질문", ev_filter == "question", act_set("ev_filter", json!("question"))),
                    filter_chip("정책 · 동기화", ev_filter == "policy", act_set("ev_filter", json!("policy"))),
                ],
            ),
        ],
    );

    let rows: Vec<UiNode> = if filtered.is_empty() {
        vec![empty_card("기록이 없습니다.", None, None)]
    } else {
        filtered
            .into_iter()
            .take(60)
            .map(|ev| {
                let target = [
                    ev.entity_type.as_deref(),
                    ev.entity_id.as_deref(),
                    ev.actor.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                hstack(
                    "sm",
                    true,
                    vec![
                        text_node(hms_time(&ev.created_at), Some("mono"), Some(Tone::Muted)),
                        badge_node(ev.kind, None, true),
                        text_node(
                            if target.is_empty() { "-".to_string() } else { target },
                            Some("muted"),
                            Some(Tone::Muted),
                        ),
                    ],
                )
            })
            .collect()
    };

    Ok(UiNode::Card {
        key: Some("panel_events".to_string()),
        title: Some("실시간 감사 기록".to_string()),
        subtitle: Some("SSE /api/v1/events/stream".to_string()),
        badge: Some(format!("{count}건")),
        badge_tone: None,
        tone: None,
        header_extra: vec![UiNode::Toggle {
            key: "ev_live".to_string(),
            label: "실시간".to_string(),
            checked: ev_live,
            disabled: false,
            write_gated: false,
            on_change: act_set("ev_live", json!(!ev_live)),
        }],
        children: vec![toolbar, vstack("xs", rows)],
    })
}
