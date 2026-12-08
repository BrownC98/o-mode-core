use std::collections::HashMap;

use omode_common::{CrossViewResponse, RuntimeAgent};
use serde_json::{Value, json};

use crate::db::HubError;
use crate::server::AppState;

use super::{
    KvItem, Tone, UiContext, UiNode, act_client, act_server, act_set, badge_node, empty_card,
    hms_time, hstack, pct_encode_query, rel_time, text_node, vstack,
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

pub(crate) async fn build_questions_tab(
    state: &AppState,
    ctx: &UiContext,
) -> Result<UiNode, HubError> {
    let q_filter = ctx.str_val("q_filter", "open");
    let q_search = ctx.str_val("q_search", "");
    let q_low = q_search.trim().to_ascii_lowercase();

    let all = state.db.list_questions(None).await?.items;
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|item| {
            if !q_filter.is_empty() && q_filter != "all" && item.status != q_filter {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "Q{} {} {}",
                item.id,
                item.text,
                item.from.as_deref().unwrap_or("")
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
                key: "q_search".to_string(),
                label: None,
                value: q_search,
                placeholder: Some("질문 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("q_search", json!("$value"))),
                on_submit: None,
            },
            hstack(
                "xs",
                true,
                vec![
                    filter_chip("답 기다림", q_filter == "open", act_set("q_filter", json!("open"))),
                    filter_chip("보낸 답", q_filter == "answered", act_set("q_filter", json!("answered"))),
                    filter_chip(
                        "전체",
                        q_filter.is_empty() || q_filter == "all",
                        act_set("q_filter", json!("")),
                    ),
                ],
            ),
        ],
    );

    let cards: Vec<UiNode> = if filtered.is_empty() {
        vec![empty_card("표시할 질문이 없습니다.", None, None)]
    } else {
        filtered
            .into_iter()
            .take(30)
            .map(|item| {
                let is_open = item.status == "open";
                let opts: Vec<String> = item
                    .opts
                    .as_ref()
                    .and_then(Value::as_array)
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
                    .unwrap_or_default();

                let choice_key = format!("qchoice:{}", item.id);
                let chosen = ctx
                    .i64_val(&choice_key)
                    .or(item.rec)
                    .or_else(|| (!opts.is_empty()).then_some(1));

                let mut meta_nodes = vec![badge_node(format!("Q{}", item.id), Some(Tone::Accent), true)];
                if let Some(iss) = item.issue {
                    let lbl = match item.todo {
                        Some(td) => format!("#{iss} · T{td}"),
                        None => format!("#{iss}"),
                    };
                    meta_nodes.push(badge_node(lbl, None, true));
                }
                if let Some(ref doc) = item.doc
                    && !doc.trim().is_empty()
                {
                    meta_nodes.push(UiNode::Button {
                        key: None,
                        label: format!("문서 {doc} ↗"),
                        variant: Some("link".to_string()),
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
                meta_nodes.push(text_node(
                    item.from.as_deref().unwrap_or("-"),
                    Some("muted"),
                    Some(Tone::Muted),
                ));
                meta_nodes.push(text_node(
                    rel_time(Some(&item.created)),
                    Some("muted"),
                    Some(Tone::Muted),
                ));

                let mut children = vec![
                    hstack("xs", true, meta_nodes),
                    UiNode::Text {
                        key: None,
                        text: item.text.clone(),
                        variant: Some("heading".to_string()),
                        tone: None,
                        bold: true,
                        clamp: None,
                        pre: false,
                    },
                ];

                if is_open {
                    if !opts.is_empty() {
                        let opt_btns: Vec<UiNode> = opts
                            .iter()
                            .enumerate()
                            .map(|(idx, lbl)| {
                                let n = (idx + 1) as i64;
                                UiNode::Button {
                                    key: None,
                                    label: format!("{n}. {lbl}"),
                                    variant: Some("chip".to_string()),
                                    size: Some("md".to_string()),
                                    pressed: chosen == Some(n),
                                    disabled: false,
                                    write_gated: false,
                                    badge: (item.rec == Some(n)).then(|| "권장".to_string()),
                                    tone: (item.rec == Some(n)).then_some(Tone::Accent),
                                    action: act_set(&choice_key, json!(n)),
                                }
                            })
                            .collect();
                        children.push(vstack("xs", opt_btns));
                    }
                    let txt_key = format!("q_txt_{}", item.id);
                    children.push(UiNode::Textarea {
                        key: txt_key.clone(),
                        label: None,
                        value: String::new(),
                        placeholder: Some("직접 입력하거나 추가 메모를 적으세요".to_string()),
                        rows: Some(2),
                        mono: false,
                        disabled: !ctx.can_write,
                    });
                    children.push(hstack(
                        "sm",
                        true,
                        vec![UiNode::Button {
                            key: Some(format!("qsend:{}", item.id)),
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
                                json!({ "id": item.id, "choice": chosen }),
                                vec![txt_key],
                                None,
                            ),
                        }],
                    ));
                } else {
                    let ans_text = item
                        .answer
                        .as_ref()
                        .map(|a| {
                            a.get("label")
                                .or_else(|| a.get("text"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| {
                                    a.get("choice").and_then(Value::as_i64).map(|c| format!("{c}번"))
                                })
                                .unwrap_or_else(|| a.to_string())
                        })
                        .unwrap_or_default();
                    children.push(text_node(
                        format!("답변 완료: {ans_text}"),
                        Some("muted"),
                        Some(Tone::Ok),
                    ));
                }

                UiNode::Card {
                    key: Some(format!("qcard:{}", item.id)),
                    title: None,
                    subtitle: None,
                    badge: None,
                    badge_tone: None,
                    tone: if is_open { None } else { Some(Tone::Muted) },
                    header_extra: vec![],
                    children,
                }
            })
            .collect()
    };

    Ok(UiNode::Card {
        key: Some("panel_questions".to_string()),
        title: Some("질문".to_string()),
        subtitle: Some("/api/v1/questions".to_string()),
        badge: Some(format!("{count}건")),
        badge_tone: (q_filter == "open" && count > 0).then_some(Tone::Warn),
        tone: None,
        header_extra: vec![],
        children: vec![toolbar, vstack("sm", cards)],
    })
}

pub(crate) fn build_agents_tab(ctx: &UiContext, cross: &CrossViewResponse) -> UiNode {
    let default_rt = ctx.runtime.as_deref().unwrap_or("");
    let agent_rt = ctx.str_val("agent_rt", default_rt);
    let agent_q = ctx.str_val("agent_q", "");
    let q_low = agent_q.trim().to_ascii_lowercase();

    let mut filtered: Vec<&RuntimeAgent> = cross
        .agents_by_runtime
        .values()
        .flatten()
        .filter(|a| {
            if !agent_rt.is_empty() && a.runtime != agent_rt {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {} {} {}",
                a.uri,
                a.role.as_deref().unwrap_or(""),
                a.program.as_deref().unwrap_or(""),
                a.model.as_deref().unwrap_or(""),
                a.project.as_deref().unwrap_or(""),
                a.status.as_deref().unwrap_or(""),
            )
            .to_ascii_lowercase();
            hay.contains(&q_low)
        })
        .collect();

    let by_uri: HashMap<&str, &RuntimeAgent> =
        filtered.iter().map(|a| (a.uri.as_str(), *a)).collect();
    let depth_of = |a: &RuntimeAgent| -> u8 {
        let mut d = 0u8;
        let mut cur = a.parent_uri.as_deref();
        while let Some(p) = cur {
            if d >= 3 {
                break;
            }
            if let Some(parent) = by_uri.get(p) {
                d += 1;
                cur = parent.parent_uri.as_deref();
            } else {
                break;
            }
        }
        d
    };
    filtered.sort_by(|a, b| depth_of(a).cmp(&depth_of(b)).then_with(|| a.uri.cmp(&b.uri)));

    let count = filtered.len();
    let toolbar = vstack(
        "xs",
        vec![
            UiNode::Input {
                key: "agent_q".to_string(),
                label: None,
                value: agent_q,
                placeholder: Some("URI · 직무 · 모델 · 프로젝트 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("agent_q", json!("$value"))),
                on_submit: None,
            },
            hstack(
                "xs",
                true,
                vec![
                    filter_chip("전체", agent_rt.is_empty(), act_set("agent_rt", json!(""))),
                    filter_chip("Herdr", agent_rt == "herdr", act_set("agent_rt", json!("herdr"))),
                    filter_chip("Paseo", agent_rt == "paseo", act_set("agent_rt", json!("paseo"))),
                    filter_chip("Loom", agent_rt == "loom", act_set("agent_rt", json!("loom"))),
                    filter_chip("Orca", agent_rt == "orca", act_set("agent_rt", json!("orca"))),
                ],
            ),
        ],
    );

    let rows: Vec<UiNode> = if filtered.is_empty() {
        vec![empty_card("표시할 에이전트가 없습니다.", None, None)]
    } else {
        filtered
            .into_iter()
            .map(|a| {
                let d = depth_of(a);
                let st = a.status.as_deref().unwrap_or("idle").to_ascii_lowercase();
                let st_tone = match st.as_str() {
                    "active" | "working" | "running" | "busy" => Tone::Warn,
                    "error" | "errored" | "failed" | "crashed" => Tone::Bad,
                    "blocked" | "waiting" | "ask" => Tone::Bad,
                    _ => Tone::Muted,
                };
                let spec = [a.program.as_deref(), a.model.as_deref(), a.effort.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let ag_key = format!("ag:{}", a.uri);
                let open = ctx.bool_val(&ag_key, false);

                let mut hextra = Vec::new();
                if let Some(ref r) = a.role
                    && !r.is_empty()
                {
                    hextra.push(badge_node(r.clone(), Some(Tone::Accent), false));
                }
                hextra.push(UiNode::Button {
                    key: None,
                    label: "포커스".to_string(),
                    variant: Some("ghost".to_string()),
                    size: Some("sm".to_string()),
                    pressed: false,
                    disabled: false,
                    write_gated: false,
                    badge: None,
                    tone: Some(Tone::Info),
                    action: act_client("focus_agent", json!({ "uri": a.uri })),
                });

                let detail = if open {
                    vec![
                        UiNode::Kv {
                            key: None,
                            items: vec![
                                KvItem {
                                    label: "부모 URI".to_string(),
                                    value: text_node(
                                        a.parent_uri.as_deref().unwrap_or("-"),
                                        Some("mono"),
                                        None,
                                    ),
                                },
                                KvItem {
                                    label: "프로젝트".to_string(),
                                    value: text_node(
                                        a.project.as_deref().unwrap_or("-"),
                                        Some("mono"),
                                        None,
                                    ),
                                },
                                KvItem {
                                    label: "상태 · 도구".to_string(),
                                    value: text_node(
                                        format!("{} · {}", a.status.as_deref().unwrap_or("-"), a.runtime),
                                        Some("body"),
                                        None,
                                    ),
                                },
                            ],
                        },
                        text_node(
                            "조회 전용 · 에이전트 제어(spawn · handoff · stop)는 각 도구에서 실행합니다.",
                            Some("muted"),
                            Some(Tone::Muted),
                        ),
                    ]
                } else {
                    vec![]
                };

                let node = UiNode::Collapsible {
                    key: Some(ag_key.clone()),
                    title: a.uri.clone(),
                    subtitle: Some(if spec.is_empty() { "-".to_string() } else { spec }),
                    open,
                    tone: Some(st_tone),
                    badge: Some(rel_time(
                        a.seen_at.as_deref().or(Some(a.updated_at.as_str())),
                    )),
                    badge_tone: Some(st_tone),
                    color: None,
                    header_extra: hextra,
                    summary: vec![],
                    on_toggle: act_set(&ag_key, json!(!open)),
                    children: detail,
                };
                if d > 0 {
                    UiNode::Stack {
                        key: None,
                        dir: "v".to_string(),
                        gap: None,
                        wrap: false,
                        align: None,
                        justify: None,
                        pad: None,
                        tone: None,
                        indent: Some(d),
                        children: vec![node],
                    }
                } else {
                    node
                }
            })
            .collect()
    };

    UiNode::Card {
        key: Some("panel_agents".to_string()),
        title: Some("에이전트 · 4도구 전체".to_string()),
        subtitle: Some("조회 전용".to_string()),
        badge: Some(format!("{count}개")),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![toolbar, vstack("xs", rows)],
    }
}

pub(crate) async fn build_docs_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let doc_filter = ctx.str_val("doc_filter", "");
    let doc_search = ctx.str_val("doc_search", "");
    let q_low = doc_search.trim().to_ascii_lowercase();

    let all = state.db.list_docs().await?.items;
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|d| {
            if !doc_filter.is_empty()
                && d.kind.as_deref().unwrap_or("").to_ascii_lowercase() != doc_filter
            {
                return false;
            }
            if q_low.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {}",
                d.id.as_deref().unwrap_or(""),
                d.title.as_deref().unwrap_or(""),
                d.path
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
                key: "doc_search".to_string(),
                label: None,
                value: doc_search,
                placeholder: Some("문서 ID · 제목 찾기".to_string()),
                input_type: Some("search".to_string()),
                mono: false,
                disabled: false,
                on_change: Some(act_set("doc_search", json!("$value"))),
                on_submit: None,
            },
            hstack(
                "xs",
                true,
                vec![
                    filter_chip("전체", doc_filter.is_empty(), act_set("doc_filter", json!(""))),
                    filter_chip("MOCK", doc_filter == "mockup", act_set("doc_filter", json!("mockup"))),
                    filter_chip("DEC", doc_filter == "decision", act_set("doc_filter", json!("decision"))),
                    filter_chip("RPT", doc_filter == "progress", act_set("doc_filter", json!("progress"))),
                ],
            ),
        ],
    );

    let rows: Vec<UiNode> = if filtered.is_empty() {
        vec![empty_card("표시할 문서가 없습니다.", None, None)]
    } else {
        filtered
            .into_iter()
            .take(30)
            .map(|d| {
                let kind_low = d.kind.as_deref().unwrap_or("").to_ascii_lowercase();
                let kind_tag = match kind_low.as_str() {
                    "mockup" => "MOCK".to_string(),
                    "decision" => "DEC".to_string(),
                    "progress" => "RPT".to_string(),
                    "" => "DOC".to_string(),
                    other => other.to_ascii_uppercase(),
                };
                let st = d.state.as_deref().unwrap_or("draft");
                let st_low = st.to_ascii_lowercase();
                let st_tone = if st_low.contains("final")
                    || st_low.contains("approved")
                    || st.contains("확정")
                    || st.contains("승인")
                {
                    Tone::Ok
                } else if st_low.contains("review") || st_low.contains("open") || st.contains("검토")
                {
                    Tone::Warn
                } else {
                    Tone::Default
                };
                let doc_ref = if !d.path.trim().is_empty() {
                    d.path.clone()
                } else {
                    d.id.clone().unwrap_or_default()
                };
                let title = d.title.as_deref().unwrap_or(&d.path);
                let url = format!("/doc?p={}", pct_encode_query(&doc_ref));

                UiNode::Card {
                    key: Some(format!("doc:{}", doc_ref)),
                    title: None,
                    subtitle: None,
                    badge: None,
                    badge_tone: None,
                    tone: None,
                    header_extra: vec![],
                    children: vec![hstack(
                        "sm",
                        true,
                        vec![
                            badge_node(kind_tag, Some(Tone::Accent), true),
                            badge_node(d.id.as_deref().unwrap_or("-"), Some(Tone::Muted), true),
                            text_node(title, Some("body"), None),
                            badge_node(st, Some(st_tone), false),
                            UiNode::Button {
                                key: None,
                                label: "열기 ↗".to_string(),
                                variant: Some("default".to_string()),
                                size: Some("sm".to_string()),
                                pressed: false,
                                disabled: false,
                                write_gated: false,
                                badge: None,
                                tone: Some(Tone::Info),
                                action: act_client(
                                    "open_url",
                                    json!({
                                        "url": url,
                                        "path": doc_ref,
                                        "doc_id": d.id.unwrap_or_default()
                                    }),
                                ),
                            },
                        ],
                    )],
                }
            })
            .collect()
    };

    Ok(UiNode::Card {
        key: Some("panel_docs".to_string()),
        title: Some("문서".to_string()),
        subtitle: Some("/api/v1/docs · /doc".to_string()),
        badge: Some(format!("{count}건")),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![toolbar, vstack("xs", rows)],
    })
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
