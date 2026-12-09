use omode_common::{BatonPolicy, INTRO_REQUIRED_PLACEHOLDERS, ProgramsPolicy, RolesDoc};
use serde_json::{Value, json};

use crate::db::HubError;
use crate::server::{
    AppState, get_sync_backups_value, read_grok_config_value, read_policy_intro, read_policy_json,
    read_role_prompts, read_ste_orwell,
};

use super::{
    KvItem, SelectOption, TableColumn, TableRow, Tone, UiContext, UiNode, act_client, act_server,
    act_set, act_set_many, badge_node, empty_card, hms_time, hstack, mask_finding_match, text_node, vstack,
};

pub(crate) fn build_roles_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let roles_doc: RolesDoc =
        serde_json::from_value(read_policy_json(state, "roles")?).map_err(HubError::Json)?;
    let prompts = read_role_prompts(state)?;
    let sel_key = ctx.str_val(
        "sel_role",
        roles_doc.roles.first().map(|r| r.key.as_str()).unwrap_or(""),
    );
    let selected = roles_doc
        .roles
        .iter()
        .find(|r| r.key == sel_key)
        .or_else(|| roles_doc.roles.first());

    let table = UiNode::Table {
        key: Some("roles_table".to_string()),
        columns: vec![
            TableColumn { id: "role".into(), label: "직무".into(), mono: false },
            TableColumn { id: "program".into(), label: "프로그램".into(), mono: true },
            TableColumn { id: "model".into(), label: "모델".into(), mono: true },
            TableColumn { id: "effort".into(), label: "추론".into(), mono: true },
            TableColumn { id: "fallback".into(), label: "폴백".into(), mono: true },
        ],
        rows: roles_doc
            .roles
            .iter()
            .map(|r| TableRow {
                id: r.key.clone(),
                selected: selected.is_some_and(|s| s.key == r.key),
                on_click: Some(act_set_many(
                    &[("sel_role", json!(r.key)), ("role_mode", json!(""))],
                    None,
                )),
                cells: vec![
                    vstack(
                        "xs",
                        vec![
                            UiNode::Text {
                                key: None,
                                text: if r.name.is_empty() { r.key.clone() } else { r.name.clone() },
                                variant: Some("body".into()),
                                tone: None,
                                bold: true,
                                clamp: None,
                                pre: false,
                            },
                            text_node(r.key.clone(), Some("mono"), Some(Tone::Muted)),
                        ],
                    ),
                    text_node(r.program.clone(), Some("mono"), None),
                    text_node(
                        if r.model.is_empty() { "-".into() } else { r.model.clone() },
                        Some("mono"),
                        None,
                    ),
                    text_node(
                        if r.effort.is_empty() { "-".into() } else { r.effort.clone() },
                        Some("mono"),
                        None,
                    ),
                    text_node(
                        if r.fallback.is_empty() { "-".into() } else { r.fallback.clone() },
                        Some("mono"),
                        None,
                    ),
                ],
            })
            .collect(),
        empty_text: Some("역할이 없습니다.".into()),
    };

    let programs: ProgramsPolicy =
        serde_json::from_value(read_policy_json(state, "programs")?).map_err(HubError::Json)?;
    let program_names: Vec<String> = programs.programs.keys().cloned().collect();
    let effort_names: Vec<String> =
        ["", "low", "medium", "high", "xhigh"].iter().map(|s| s.to_string()).collect();
    let can = ctx.can_write;
    let fields = |kf: &dyn Fn(&str) -> String, program: &str, model: &str, effort: &str, fallback: &str, duty: &str| {
        vec![
            UiNode::Grid {
                key: None,
                columns: 2,
                gap: Some("sm".into()),
                min_col_px: None,
                children: vec![
                    role_select(&kf("program"), "프로그램", program, &program_names, can),
                    role_select(&kf("effort"), "추론 강도", effort, &effort_names, can),
                ],
            },
            role_input(&kf("model"), "모델", model, true, can, Some("자유 입력 (예: claude-opus-5-5)")),
            role_input(&kf("fallback"), "폴백 모델", fallback, true, can, None),
            role_input(&kf("duty"), "설명 (duty)", duty, false, can, None),
        ]
    };
    let free_note = text_node(
        "프로그램 · 모델 · 추론 강도는 직무마다 자유롭게 고릅니다. cursor 는 자동으로 grok 으로 바뀝니다.",
        Some("muted"),
        Some(Tone::Muted),
    );

    let form_card = if ctx.str_val("role_mode", "") == "new" {
        let keys: Vec<String> = ["key", "name", "program", "model", "effort", "fallback", "duty", "prompt"]
            .iter()
            .map(|f| format!("role_new_{f}"))
            .collect();
        let mut children = vec![
            UiNode::Grid {
                key: None,
                columns: 2,
                gap: Some("sm".into()),
                min_col_px: None,
                children: vec![
                    role_input("role_new_key", "키", "", true, can, Some("영문 소문자·숫자·- (예: data-analyst)")),
                    role_input("role_new_name", "이름", "", false, can, Some("예: 데이터 분석가")),
                ],
            },
        ];
        children.extend(fields(&|f| format!("role_new_{f}"), "claude", "", "", "", ""));
        children.push(free_note);
        children.push(role_textarea("role_new_prompt", "역할 지시문".into(), String::new(), can));
        children.push(hstack(
            "sm",
            true,
            vec![
                role_button(
                    Some("btn_role_create".into()),
                    "직무 생성",
                    "primary",
                    true,
                    !can,
                    act_server("create_role", Value::Null, keys, None),
                ),
                role_button(None, "취소", "default", false, false, act_set("role_mode", json!(""))),
            ],
        ));
        UiNode::Card {
            key: Some("role_new".into()),
            title: Some("새 직무".into()),
            subtitle: Some("policy/roles.json + roles/<키>.md".into()),
            badge: None,
            badge_tone: None,
            tone: None,
            header_extra: vec![],
            children,
        }
    } else if let Some(role) = selected {
        let k = &role.key;
        let keys: Vec<String> = ["name", "program", "effort", "model", "fallback", "duty", "prompt"]
            .iter()
            .map(|f| format!("role_{f}:{k}"))
            .collect();
        let mut children = vec![role_input(&format!("role_name:{k}"), "이름", &role.name, false, can, None)];
        children.extend(fields(
            &|f| format!("role_{f}:{k}"),
            &role.program,
            &role.model,
            &role.effort,
            &role.fallback,
            &role.duty,
        ));
        children.push(free_note);
        children.push(role_textarea(
            &format!("role_prompt:{k}"),
            format!("역할 지시문 (roles/{k}.md)"),
            prompts.get(k).cloned().unwrap_or_default(),
            can,
        ));
        let label = if role.name.is_empty() { k.clone() } else { role.name.clone() };
        children.push(hstack(
            "sm",
            true,
            vec![
                role_button(
                    Some(format!("btn_role_save:{k}")),
                    "역할 저장",
                    "primary",
                    true,
                    !can,
                    act_server("save_role", json!({ "key": k }), keys, None),
                ),
                role_button(None, "새로고침", "default", false, false, act_client("refresh", Value::Null)),
                role_button(
                    Some(format!("btn_role_delete:{k}")),
                    "직무 삭제",
                    "danger",
                    true,
                    !can || roles_doc.roles.len() <= 1,
                    act_server(
                        "delete_role",
                        json!({ "key": k }),
                        vec![],
                        Some(&format!("{label}({k}) 직무를 삭제할까요?")),
                    ),
                ),
            ],
        ));
        UiNode::Card {
            key: Some(format!("role_form:{k}")),
            title: Some(format!("직무 편집 · {k}")),
            subtitle: Some(format!("roles/{k}.md")),
            badge: Some(role.program.clone()),
            badge_tone: Some(Tone::Accent),
            tone: None,
            header_extra: vec![],
            children,
        }
    } else {
        empty_card("선택된 역할이 없습니다.", None, None)
    };

    let layout = if ctx.is_wide() {
        UiNode::Grid {
            key: None,
            columns: 2,
            gap: Some("md".into()),
            min_col_px: Some(320),
            children: vec![
                UiNode::Card {
                    key: None,
                    title: Some("역할 목록".into()),
                    subtitle: Some("policy/roles.json".into()),
                    badge: Some(format!("{}개", roles_doc.roles.len())),
                    badge_tone: None,
                    tone: None,
                    header_extra: vec![],
                    children: vec![table],
                },
                form_card,
            ],
        }
    } else {
        vstack("md", vec![table, form_card])
    };

    Ok(vstack(
        "sm",
        vec![
            hstack(
                "sm",
                true,
                vec![
                    text_node(
                        "직무를 만들고 · 고치고 · 지웁니다. 저장한 뒤 4도구 동기화에서 미리보기 후 반영합니다.",
                        Some("muted"),
                        Some(Tone::Muted),
                    ),
                    role_button(
                        Some("btn_role_new".into()),
                        "+ 새 직무 추가",
                        "default",
                        true,
                        !can,
                        act_set("role_mode", json!("new")),
                    ),
                ],
            ),
            layout,
        ],
    ))
}

fn role_input(key: &str, label: &str, value: &str, mono: bool, can: bool, ph: Option<&str>) -> UiNode {
    UiNode::Input {
        key: key.to_string(),
        label: Some(label.into()),
        value: value.to_string(),
        placeholder: ph.map(str::to_string),
        input_type: Some("text".into()),
        mono,
        disabled: !can,
        on_change: None,
        on_submit: None,
    }
}

/// Select with the current value kept as an option, so free values stay visible.
fn role_select(key: &str, label: &str, value: &str, names: &[String], can: bool) -> UiNode {
    let mut opts: Vec<String> = names.to_vec();
    if !opts.iter().any(|o| o == value) {
        opts.push(value.to_string());
    }
    UiNode::Select {
        key: key.to_string(),
        label: Some(label.into()),
        value: value.to_string(),
        options: opts
            .into_iter()
            .map(|v| SelectOption { label: if v.is_empty() { "기본".into() } else { v.clone() }, value: v })
            .collect(),
        disabled: !can,
        on_change: None,
    }
}

fn role_textarea(key: &str, label: String, value: String, can: bool) -> UiNode {
    UiNode::Textarea {
        key: key.to_string(),
        label: Some(label),
        value,
        placeholder: None,
        rows: Some(8),
        mono: true,
        disabled: !can,
    }
}

fn role_button(
    key: Option<String>,
    label: &str,
    variant: &str,
    write_gated: bool,
    disabled: bool,
    action: super::UiAction,
) -> UiNode {
    UiNode::Button {
        key,
        label: label.into(),
        variant: Some(variant.into()),
        size: Some("md".into()),
        pressed: false,
        disabled,
        write_gated,
        badge: None,
        tone: None,
        action,
    }
}

pub(crate) async fn build_baton_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let baton: BatonPolicy =
        serde_json::from_value(read_policy_json(state, "baton")?).map_err(HubError::Json)?;
    let log_val = state.db.list_baton().await?;
    let log_items = log_val
        .get("log")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let cfg_card = UiNode::Card {
        key: Some("baton_cfg".into()),
        title: Some("바통 기본 설정".into()),
        subtitle: Some("policy/baton.json".into()),
        badge: None,
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![
            UiNode::Kv {
                key: None,
                items: vec![
                    KvItem {
                        label: "대상 프로그램".into(),
                        value: hstack(
                            "xs",
                            true,
                            vec![
                                text_node(baton.target_provider.clone(), Some("mono"), None),
                                badge_node("정책 고정", None, false),
                            ],
                        ),
                    },
                    KvItem {
                        label: "기본 모델 · 추론".into(),
                        value: hstack(
                            "xs",
                            true,
                            vec![
                                text_node(
                                    format!("{} · {}", baton.default_model, baton.default_effort),
                                    Some("mono"),
                                    None,
                                ),
                                badge_node("정책 고정", None, false),
                            ],
                        ),
                    },
                    KvItem {
                        label: "옛 프로그램".into(),
                        value: hstack(
                            "xs",
                            true,
                            vec![
                                text_node("cursor → grok", Some("mono"), None),
                                badge_node("정책 고정", None, false),
                            ],
                        ),
                    },
                ],
            },
            UiNode::Grid {
                key: None,
                columns: 2,
                gap: Some("sm".into()),
                min_col_px: None,
                children: vec![
                    UiNode::Input {
                        key: "baton_retry".into(),
                        label: Some("재시도 간격 (분)".into()),
                        value: baton.retry_minutes.to_string(),
                        placeholder: None,
                        input_type: Some("number".into()),
                        mono: true,
                        disabled: !ctx.can_write,
                        on_change: None,
                        on_submit: None,
                    },
                    UiNode::Input {
                        key: "baton_fbh".into(),
                        label: Some("폴백 유지 (시간)".into()),
                        value: baton.fallback_hours.to_string(),
                        placeholder: None,
                        input_type: Some("number".into()),
                        mono: true,
                        disabled: !ctx.can_write,
                        on_change: None,
                        on_submit: None,
                    },
                ],
            },
            UiNode::Textarea {
                key: "baton_tpl".into(),
                label: Some("인계 템플릿 (switchTemplate)".into()),
                value: baton.switch_template.clone(),
                placeholder: None,
                rows: Some(4),
                mono: true,
                disabled: !ctx.can_write,
            },
            UiNode::Button {
                key: Some("btn_baton_save".into()),
                label: "바통 저장".into(),
                variant: Some("primary".into()),
                size: Some("md".into()),
                pressed: false,
                disabled: !ctx.can_write,
                write_gated: true,
                badge: None,
                tone: None,
                action: act_server(
                    "save_baton",
                    Value::Null,
                    vec!["baton_retry".into(), "baton_fbh".into(), "baton_tpl".into()],
                    None,
                ),
            },
        ],
    };

    let model_table = UiNode::Card {
        key: Some("baton_table_card".into()),
        title: Some("모델 선택 표".into()),
        subtitle: None,
        badge: Some(format!("{}건", baton.table.len())),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![UiNode::Table {
            key: None,
            columns: vec![
                TableColumn { id: "idx".into(), label: "#".into(), mono: true },
                TableColumn { id: "match".into(), label: "조건".into(), mono: true },
                TableColumn { id: "model".into(), label: "모델".into(), mono: true },
                TableColumn { id: "effort".into(), label: "추론".into(), mono: true },
            ],
            rows: baton
                .table
                .iter()
                .enumerate()
                .map(|(i, row)| TableRow {
                    id: format!("bt_{i}"),
                    selected: false,
                    on_click: None,
                    cells: vec![
                        text_node((i + 1).to_string(), Some("mono"), None),
                        text_node(
                            row.get("match").map(Value::to_string).unwrap_or_else(|| "{}".into()),
                            Some("mono"),
                            None,
                        ),
                        text_node(
                            row.get("model").and_then(Value::as_str).unwrap_or("-"),
                            Some("mono"),
                            None,
                        ),
                        text_node(
                            row.get("thinkingOptionId")
                                .or_else(|| row.get("effort"))
                                .and_then(Value::as_str)
                                .unwrap_or("-"),
                            Some("mono"),
                            None,
                        ),
                    ],
                })
                .collect(),
            empty_text: Some("항목이 없습니다.".into()),
        }],
    };

    let log_rows: Vec<UiNode> = if log_items.is_empty() {
        vec![empty_card("교대 기록이 없습니다.", None, None)]
    } else {
        log_items
            .iter()
            .take(30)
            .map(|e| {
                let at = e.get("at").and_then(Value::as_str).unwrap_or("");
                let from = e.get("from").and_then(Value::as_str).unwrap_or("-");
                let to = e.get("to").and_then(Value::as_str).unwrap_or("-");
                let reason = e
                    .get("reason")
                    .or_else(|| e.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let model = e.get("model").and_then(Value::as_str).unwrap_or("-");
                hstack(
                    "sm",
                    true,
                    vec![
                        text_node(hms_time(at), Some("mono"), Some(Tone::Muted)),
                        text_node(format!("{from} → {to} · {reason}"), Some("body"), None),
                        badge_node(model, None, true),
                    ],
                )
            })
            .collect()
    };

    let log_card = UiNode::Card {
        key: Some("baton_log_card".into()),
        title: Some("교대 기록".into()),
        subtitle: Some("/api/v1/baton/log".into()),
        badge: Some(format!("{}건", log_items.len())),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![vstack("xs", log_rows)],
    };

    if ctx.is_wide() {
        Ok(UiNode::Grid {
            key: None,
            columns: 2,
            gap: Some("md".into()),
            min_col_px: Some(320),
            children: vec![vstack("md", vec![cfg_card, model_table]), log_card],
        })
    } else {
        Ok(vstack("md", vec![cfg_card, model_table, log_card]))
    }
}

pub(crate) fn build_programs_tab(state: &AppState, ctx: &UiContext) -> Result<UiNode, HubError> {
    let progs: ProgramsPolicy =
        serde_json::from_value(read_policy_json(state, "programs")?).map_err(HubError::Json)?;
    let grok = read_grok_config_value();

    let grok_avail = grok.get("available").and_then(Value::as_bool).unwrap_or(false);
    let grok_children = if grok_avail {
        let pm = grok.get("permissionMode").and_then(Value::as_str).unwrap_or("(없음)");
        let fu = grok.get("followUpBehavior").and_then(Value::as_str).unwrap_or("(없음)");
        vec![UiNode::Kv {
            key: None,
            items: vec![
                KvItem {
                    label: "permission_mode".into(),
                    value: hstack(
                        "xs",
                        true,
                        vec![
                            text_node(pm, Some("mono"), None),
                            badge_node(
                                if pm == "always-approve" { "정상" } else { "권장: always-approve" },
                                Some(if pm == "always-approve" { Tone::Ok } else { Tone::Warn }),
                                false,
                            ),
                        ],
                    ),
                },
                KvItem {
                    label: "follow_up_behavior".into(),
                    value: hstack(
                        "xs",
                        true,
                        vec![
                            text_node(fu, Some("mono"), None),
                            badge_node(
                                if fu == "steer" { "정상" } else { "권장: steer" },
                                Some(if fu == "steer" { Tone::Ok } else { Tone::Warn }),
                                false,
                            ),
                        ],
                    ),
                },
            ],
        }]
    } else {
        vec![text_node(
            grok.get("reason")
                .and_then(Value::as_str)
                .unwrap_or("~/.grok/config.toml을 찾을 수 없습니다."),
            Some("muted"),
            Some(Tone::Muted),
        )]
    };

    let grok_card = UiNode::Card {
        key: Some("grok_cfg_card".into()),
        title: Some("Grok Build 설정 점검".into()),
        subtitle: Some("~/.grok/config.toml".into()),
        badge: None,
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: grok_children,
    };

    let mut collect_keys = Vec::new();
    let mut prog_keys: Vec<&String> = progs.programs.keys().collect();
    prog_keys.sort();

    let mut prog_rows = Vec::new();
    for k in prog_keys {
        let v = &progs.programs[k];
        let name = v.get("name").and_then(Value::as_str).unwrap_or(k);
        let cmd_str = v
            .get("command")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let style = v.get("modelStyle").and_then(Value::as_str).unwrap_or("-");
        let input_key = format!("prog_cmd:{k}");
        collect_keys.push(input_key.clone());
        prog_rows.push(UiNode::Card {
            key: Some(format!("prog_row:{k}")),
            title: None,
            subtitle: None,
            badge: None,
            badge_tone: None,
            tone: None,
            header_extra: vec![],
            children: vec![
                hstack(
                    "sm",
                    true,
                    vec![
                        badge_node(k.clone(), Some(Tone::Accent), true),
                        text_node(name, Some("body"), None),
                        badge_node(format!("style:{style}"), Some(Tone::Muted), true),
                    ],
                ),
                UiNode::Input {
                    key: input_key,
                    label: Some("실행 명령 (공백 구분)".into()),
                    value: cmd_str,
                    placeholder: None,
                    input_type: Some("text".into()),
                    mono: true,
                    disabled: !ctx.can_write,
                    on_change: None,
                    on_submit: None,
                },
            ],
        });
    }

    let progs_card = UiNode::Card {
        key: Some("progs_card".into()),
        title: Some("프로그램 명령".into()),
        subtitle: Some("policy/programs.json".into()),
        badge: Some(format!("{}개", progs.programs.len())),
        badge_tone: None,
        tone: None,
        header_extra: vec![UiNode::Button {
            key: Some("btn_prog_save".into()),
            label: "프로그램 저장".into(),
            variant: Some("primary".into()),
            size: Some("sm".into()),
            pressed: false,
            disabled: !ctx.can_write,
            write_gated: true,
            badge: None,
            tone: None,
            action: act_server("save_programs", Value::Null, collect_keys, None),
        }],
        children: vec![
            vstack("sm", prog_rows),
            text_node("별칭 cursor → grok은 정책 고정입니다.", Some("muted"), Some(Tone::Muted)),
        ],
    };

    Ok(vstack("md", vec![grok_card, progs_card]))
}

pub(crate) fn build_sync_tab(
    state: &AppState,
    ctx: &UiContext,
    sync_status: Option<&Value>,
    cached_report: Option<&Value>,
) -> Result<UiNode, HubError> {
    let fallback_st = json!({ "available": false, "reason": "동기화 상태를 불러오지 못했습니다." });
    let sync_st = sync_status.unwrap_or(&fallback_st);
    let backups = get_sync_backups_value(state)?;
    let avail = sync_st.get("available").and_then(Value::as_bool).unwrap_or(false);
    let reason = sync_st.get("reason").and_then(Value::as_str);

    let report = cached_report
        .or_else(|| sync_st.get("report").filter(|v| !v.is_null()));

    let mut nodes = Vec::new();
    if !avail {
        nodes.push(UiNode::Card {
            key: Some("sync_unavail".into()),
            title: Some("호스트 직접 동기화 불가".into()),
            subtitle: None,
            badge: Some("호스트 전용".into()),
            badge_tone: Some(Tone::Warn),
            tone: Some(Tone::Warn),
            header_extra: vec![],
            children: vec![text_node(
                reason.unwrap_or("~/.o-mode/local.json 없음"),
                Some("body"),
                Some(Tone::Warn),
            )],
        });
    }

    let targets = sync_st.get("targets").and_then(Value::as_object);
    let tgt_nodes: Vec<UiNode> = ["herdr", "paseo", "loom", "orca"]
        .into_iter()
        .map(|rt| {
            let t = targets.and_then(|m| m.get(rt));
            let configured = t.and_then(|v| v.get("configured")).and_then(Value::as_bool).unwrap_or(false);
            let enabled = t.and_then(|v| v.get("enabled")).and_then(Value::as_bool).unwrap_or(false);
            let path = t.and_then(|v| v.get("path")).and_then(Value::as_str).unwrap_or("");
            let label = format!("{}{}", rt[..1].to_ascii_uppercase(), &rt[1..]);
            hstack(
                "sm",
                true,
                vec![
                    UiNode::Toggle {
                        key: format!("tgt:{rt}"),
                        label: format!("{label} ({})", if enabled { "켜짐" } else { "꺼짐" }),
                        checked: enabled,
                        disabled: !avail || !configured || !ctx.can_write,
                        write_gated: true,
                        on_change: act_server(
                            "toggle_sync_target",
                            json!({ "target": rt, "enabled": !enabled }),
                            vec![],
                            None,
                        ),
                    },
                    text_node(
                        if !path.is_empty() {
                            path
                        } else if configured {
                            "설정됨"
                        } else {
                            "미설정"
                        },
                        Some("mono"),
                        Some(Tone::Muted),
                    ),
                ],
            )
        })
        .collect();

    nodes.push(UiNode::Card {
        key: Some("sync_targets_card".into()),
        title: Some("도구별 활성화".into()),
        subtitle: Some("켜진 도구만 동기화합니다".into()),
        badge: None,
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![vstack("sm", tgt_nodes)],
    });

    let rep_badge = report.map(|r| {
        let total = r.get("total").and_then(Value::as_i64).unwrap_or(0);
        let changed = r.get("changedCount").and_then(Value::as_i64).unwrap_or(0);
        format!("{total}개 중 {changed}개 다름")
    });
    let rep_rows: Vec<TableRow> = report
        .and_then(|r| r.get("results"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, r)| {
                    let changed = r.get("changed").and_then(Value::as_bool).unwrap_or(false);
                    TableRow {
                        id: format!("sr_{i}"),
                        selected: false,
                        on_click: None,
                        cells: vec![
                            text_node(r.get("adapter").and_then(Value::as_str).unwrap_or("-"), Some("body"), None),
                            text_node(r.get("label").and_then(Value::as_str).unwrap_or("-"), Some("body"), None),
                            text_node(r.get("target").and_then(Value::as_str).unwrap_or("-"), Some("mono"), None),
                            text_node(r.get("kind").and_then(Value::as_str).unwrap_or("-"), Some("mono"), Some(Tone::Muted)),
                            badge_node(
                                if changed { "다름" } else { "일치" },
                                Some(if changed { Tone::Warn } else { Tone::Ok }),
                                false,
                            ),
                        ],
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    nodes.push(UiNode::Card {
        key: Some("sync_drift_card".into()),
        title: Some("드리프트 미리보기 · 반영".into()),
        subtitle: Some("POST /api/v1/sync".into()),
        badge: rep_badge.or_else(|| Some("미리보기 없음".into())),
        badge_tone: None,
        tone: None,
        header_extra: vec![
            UiNode::Button {
                key: Some("btn_sync_dry".into()),
                label: "미리보기 (dry-run)".into(),
                variant: Some("default".into()),
                size: Some("sm".into()),
                pressed: false,
                disabled: !avail || !ctx.can_write,
                write_gated: true,
                badge: None,
                tone: None,
                action: act_server("sync_dry_run", Value::Null, vec![], None),
            },
            UiNode::Button {
                key: Some("btn_sync_apply".into()),
                label: "지금 동기화 (apply)".into(),
                variant: Some("primary".into()),
                size: Some("sm".into()),
                pressed: false,
                disabled: !avail || !ctx.can_write,
                write_gated: true,
                badge: None,
                tone: None,
                action: act_server(
                    "sync_apply",
                    Value::Null,
                    vec![],
                    Some("변경 파일을 백업 후 4도구에 반영합니다. 계속할까요?"),
                ),
            },
        ],
        children: vec![UiNode::Table {
            key: None,
            columns: vec![
                TableColumn { id: "adapter".into(), label: "도구".into(), mono: false },
                TableColumn { id: "label".into(), label: "대상".into(), mono: false },
                TableColumn { id: "target".into(), label: "경로".into(), mono: true },
                TableColumn { id: "kind".into(), label: "종류".into(), mono: true },
                TableColumn { id: "state".into(), label: "상태".into(), mono: false },
            ],
            rows: rep_rows,
            empty_text: Some("표시할 동기화 대상이 없습니다. 미리보기를 실행하세요.".into()),
        }],
    });

    let bk_dir = backups
        .get("backupDir")
        .and_then(Value::as_str)
        .unwrap_or("~/.o-mode/backups");
    let bk_items = backups
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let bk_nodes: Vec<UiNode> = if bk_items.is_empty() {
        vec![empty_card("백업이 없습니다.", None, None)]
    } else {
        bk_items
            .iter()
            .map(|b| {
                let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                let fc = b.get("fileCount").and_then(Value::as_i64).unwrap_or(0);
                hstack(
                    "sm",
                    true,
                    vec![
                        text_node(id, Some("mono"), None),
                        text_node(format!("{fc}개 파일"), Some("muted"), Some(Tone::Muted)),
                        UiNode::Button {
                            key: None,
                            label: "복원".into(),
                            variant: Some("default".into()),
                            size: Some("sm".into()),
                            pressed: false,
                            disabled: !avail || !ctx.can_write,
                            write_gated: true,
                            badge: None,
                            tone: None,
                            action: act_server(
                                "sync_restore",
                                json!({ "backup": id }),
                                vec![],
                                Some(&format!("백업 {id} 로 복원할까요?")),
                            ),
                        },
                    ],
                )
            })
            .collect()
    };

    nodes.push(UiNode::Card {
        key: Some("sync_backups_card".into()),
        title: Some("백업 · 복원".into()),
        subtitle: Some(bk_dir.into()),
        badge: Some(format!("{}개", bk_items.len())),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![vstack("xs", bk_nodes)],
    });

    Ok(vstack("md", nodes))
}

pub(crate) async fn build_security_tab(
    state: &AppState,
    ctx: &UiContext,
) -> Result<UiNode, HubError> {
    let ste = read_ste_orwell(state).unwrap_or_else(|_| "불러오지 못했습니다.".into());
    let intro_res = read_policy_intro(state).ok();
    let last_cp = if ctx.can_write {
        state.ui_cache.read().await.last_check_public.clone()
    } else {
        None
    };

    let ste_card = UiNode::Card {
        key: Some("sec_ste".into()),
        title: Some("STE-Orwell 내장 규칙".into()),
        subtitle: Some("policy/ste-orwell.md".into()),
        badge: Some("정책 고정".into()),
        badge_tone: None,
        tone: None,
        header_extra: vec![],
        children: vec![UiNode::Text {
            key: None,
            text: ste,
            variant: Some("mono".into()),
            tone: None,
            bold: false,
            clamp: None,
            pre: true,
        }],
    };

    let intro_card = if let Some((content, storage)) = intro_res {
        UiNode::Card {
            key: Some("sec_intro".into()),
            title: Some("에이전트 부트 프롬프트 (intro.md)".into()),
            subtitle: Some(format!(
                "필수 치환자: {}",
                INTRO_REQUIRED_PLACEHOLDERS.join(" ")
            )),
            badge: Some(storage.into()),
            badge_tone: None,
            tone: None,
            header_extra: vec![],
            children: vec![
                UiNode::Textarea {
                    key: "policy_intro_content".into(),
                    label: None,
                    value: content,
                    placeholder: None,
                    rows: Some(7),
                    mono: true,
                    disabled: !ctx.can_write,
                },
                UiNode::Button {
                    key: Some("btn_intro_save".into()),
                    label: "부트 프롬프트 저장".into(),
                    variant: Some("primary".into()),
                    size: Some("sm".into()),
                    pressed: false,
                    disabled: !ctx.can_write,
                    write_gated: true,
                    badge: None,
                    tone: None,
                    action: act_server(
                        "save_intro",
                        Value::Null,
                        vec!["policy_intro_content".into()],
                        None,
                    ),
                },
            ],
        }
    } else {
        empty_card("policy/intro.md를 찾을 수 없습니다.", None, None)
    };

    let a = &ctx.auth;
    let mut auth_header = Vec::new();
    if a.write_auth_required && a.authenticated {
        auth_header.push(UiNode::Button {
            key: Some("btn_lock".into()),
            label: "토큰 잠그기".into(),
            variant: Some("default".into()),
            size: Some("sm".into()),
            pressed: false,
            disabled: false,
            write_gated: false,
            badge: None,
            tone: None,
            action: act_client("clear_token", Value::Null),
        });
    }
    let auth_card = UiNode::Card {
        key: Some("sec_auth".into()),
        title: Some("허브 인증 상태".into()),
        subtitle: None,
        badge: Some(a.auth_mode.clone()),
        badge_tone: None,
        tone: None,
        header_extra: auth_header,
        children: vec![UiNode::Kv {
            key: None,
            items: vec![
                KvItem {
                    label: "인증 모드".into(),
                    value: text_node(a.auth_mode.clone(), Some("mono"), None),
                },
                KvItem {
                    label: "쓰기 토큰".into(),
                    value: if a.write_auth_required {
                        if a.authenticated {
                            badge_node("인증됨", Some(Tone::Ok), false)
                        } else {
                            badge_node("필요 (보기 전용)", Some(Tone::Warn), false)
                        }
                    } else {
                        badge_node("꺼짐 (루프백)", None, false)
                    },
                },
                KvItem {
                    label: "조회 토큰".into(),
                    value: if a.read_auth_required {
                        badge_node("필수", Some(Tone::Warn), false)
                    } else {
                        badge_node("허용 (D3=2)", Some(Tone::Ok), false)
                    },
                },
                KvItem {
                    label: "정책 저장 위치".into(),
                    value: text_node(a.policy_storage.clone(), Some("mono"), None),
                },
            ],
        }],
    };

    let cp_children = if let Some(ref r) = last_cp {
        let ok = r.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let scope = r.get("scope").and_then(Value::as_str).unwrap_or("-");
        let scanned = r.get("scannedFiles").and_then(Value::as_i64).unwrap_or(0);
        let extra = r.get("extraRules").and_then(Value::as_i64).unwrap_or(0);
        let findings = r.get("findings").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = vec![hstack(
            "sm",
            true,
            vec![
                badge_node(
                    if ok {
                        "✓ 0 findings · 통과".to_string()
                    } else {
                        format!("발견 {}건", findings.len())
                    },
                    Some(if ok { Tone::Ok } else { Tone::Bad }),
                    false,
                ),
                text_node(
                    format!("범위 {scope} · 파일 {scanned}개 · 추가 규칙 {extra}개"),
                    Some("muted"),
                    Some(Tone::Muted),
                ),
            ],
        )];
        if !findings.is_empty() {
            let text = findings
                .iter()
                .map(|x| {
                    format!(
                        "{}:{} [{}] {}",
                        x.get("file").and_then(Value::as_str).unwrap_or("-"),
                        x.get("line").and_then(Value::as_i64).unwrap_or(0),
                        x.get("rule").and_then(Value::as_str).unwrap_or("-"),
                        mask_finding_match(x.get("match").and_then(Value::as_str).unwrap_or(""))
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            out.push(UiNode::Text {
                key: None,
                text,
                variant: Some("mono".into()),
                tone: Some(Tone::Bad),
                bold: false,
                clamp: None,
                pre: true,
            });
        }
        out
    } else if !ctx.can_write {
        vec![text_node(
            "쓰기 토큰 인증 후 공개 안전 검사 실행과 결과를 볼 수 있습니다.",
            Some("muted"),
            Some(Tone::Muted),
        )]
    } else {
        vec![text_node(
            "검사를 누르면 비밀번호 · 경로 · IP · 금지어를 점검합니다.",
            Some("muted"),
            Some(Tone::Muted),
        )]
    };

    let cp_card = UiNode::Card {
        key: Some("sec_cp".into()),
        title: Some("공개 저장소 안전 검사".into()),
        subtitle: Some("POST /api/v1/check-public".into()),
        badge: None,
        badge_tone: None,
        tone: None,
        header_extra: vec![UiNode::Button {
            key: Some("btn_cp".into()),
            label: "지금 검사".into(),
            variant: Some("primary".into()),
            size: Some("sm".into()),
            pressed: false,
            disabled: !ctx.can_write,
            write_gated: true,
            badge: None,
            tone: None,
            action: act_server("check_public", Value::Null, vec![], None),
        }],
        children: cp_children,
    };

    if ctx.is_wide() {
        Ok(UiNode::Grid {
            key: None,
            columns: 2,
            gap: Some("md".into()),
            min_col_px: Some(320),
            children: vec![
                vstack("md", vec![ste_card, intro_card]),
                vstack("md", vec![auth_card, cp_card]),
            ],
        })
    } else {
        Ok(vstack("md", vec![auth_card, cp_card, intro_card, ste_card]))
    }
}
