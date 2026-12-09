use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use omode_common::{BatonPolicy, ProgramsPolicy};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db::HubError;
use crate::server::{
    AppError, AppState, RoleInput, delete_role, execute_check_public, execute_sync,
    execute_sync_restore, read_policy_json, save_policy_doc, save_policy_intro,
    update_local_config_targets, upsert_role,
};

use super::{
    UiTreeResponse, auth_meta_for, build_ui_tree, mask_finding_match, normalize_runtime_opt,
    normalize_tab, normalize_viewport, question_part_id,
};

#[derive(Debug, Deserialize)]
pub struct UiActionRequest {
    pub action: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub fields: HashMap<String, String>,
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub viewport: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub state: Map<String, Value>,
}

#[derive(Debug, Serialize)]
pub struct UiActionResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_keys: Vec<String>,
    /// View-state keys the client sets after the action (e.g. select a new role).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub set_state: Map<String, Value>,
    pub tree: UiTreeResponse,
}

fn field_str<'a>(fields: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    fields.get(key).map(String::as_str)
}

pub async fn post_ui_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut req): Json<UiActionRequest>,
) -> Result<Json<UiActionResponse>, AppError> {
    let mut clear_keys: Vec<String> = Vec::new();
    let mut set_state: Map<String, Value> = Map::new();
    let action_name = req.action.trim().to_string();
    let action_name = action_name.as_str();

    let message = match action_name {
        "ack_issue" => {
            let as_id = |v: &Value| {
                v.as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
            };
            let ids: Vec<String> = match req.payload.get("ids") {
                Some(Value::Array(a)) => a.iter().filter_map(as_id).collect(),
                Some(_) => Vec::new(),
                None => req.payload.get("id").and_then(as_id).into_iter().collect(),
            };
            if ids.is_empty() {
                return Err(HubError::bad_request("missing_issue_id", "Missing issue id").into());
            }
            for id in &ids {
                state.db.ack_issue(id, Some("console")).await?;
            }
            // Collapse the inbox once no closed issue waits for ack, so it starts closed next time.
            let left = state.db.list_issues(Some("closed")).await?;
            if !left.items.iter().any(|i| i.acked_at.as_deref().is_none_or(|s| s.trim().is_empty())) {
                clear_keys.push("issue_inbox_open".to_string());
            }
            String::new()
        }
        "answer_question" => {
            let qid = req
                .payload
                .get("id")
                .and_then(Value::as_i64)
                .ok_or_else(|| HubError::bad_request("missing_question_id", "Missing question id"))?;
            let q = state
                .db
                .get_question(&qid.to_string())
                .await?
                .ok_or_else(|| HubError::not_found("question_not_found", format!("Q{qid} not found")))?;
            let txt_key = format!("q_txt_{qid}");
            let text = field_str(&req.fields, &txt_key)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let parts_arr = q.parts.as_ref().and_then(Value::as_array).filter(|a| !a.is_empty());
            if let Some(parts) = parts_arr {
                let mut part_answers = serde_json::Map::new();
                let mut summary_bits = Vec::new();
                let payload_parts = req.payload.get("parts").and_then(Value::as_object);
                let payload_part_texts = req.payload.get("part_texts").and_then(Value::as_object);
                for (idx, part) in parts.iter().enumerate() {
                    let pid = question_part_id(part, idx);
                    let p_opts = part.get("opts").and_then(Value::as_array);
                    let p_txt_key = format!("q_ptxt_{qid}_{pid}");
                    let p_text = payload_part_texts
                        .and_then(|m| m.get(&pid))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            field_str(&req.fields, &p_txt_key)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        });
                    let p_choice = if p_text.is_some() {
                        None
                    } else {
                        payload_parts
                            .and_then(|m| m.get(&pid))
                            .and_then(Value::as_i64)
                            .or_else(|| part.get("rec").and_then(Value::as_i64))
                            .or_else(|| p_opts.filter(|a| !a.is_empty()).map(|_| 1))
                    };
                    clear_keys.push(p_txt_key);
                    clear_keys.push(format!("qpick:{qid}:{pid}"));
                    clear_keys.push(format!("qown:{qid}:{pid}"));
                    clear_keys.push(format!("qown_open:{qid}:{pid}"));
                    req.state.remove(&format!("qpick:{qid}:{pid}"));
                    req.state.remove(&format!("qown:{qid}:{pid}"));
                    req.state.remove(&format!("qown_open:{qid}:{pid}"));

                    let p_opt_label = p_choice.and_then(|c| {
                        let i = usize::try_from(c - 1).ok()?;
                        let o = p_opts?.get(i)?;
                        o.as_str()
                            .map(str::to_string)
                            .or_else(|| o.get("label").and_then(Value::as_str).map(str::to_string))
                            .or_else(|| o.get("text").and_then(Value::as_str).map(str::to_string))
                    });
                    let p_label = p_text
                        .as_ref()
                        .map(|t| {
                            if t.starts_with("기타") {
                                t.clone()
                            } else {
                                format!("기타 — {t}")
                            }
                        })
                        .or(p_opt_label)
                        .or_else(|| p_choice.map(|c| format!("{c}번")))
                        .unwrap_or_default();
                    let mut p_obj = json!({ "choice": p_choice, "label": p_label });
                    if let Some(t) = p_text {
                        p_obj["text"] = json!(t);
                    }
                    if !p_label.is_empty() {
                        summary_bits.push(format!("{pid}: {p_label}"));
                    }
                    part_answers.insert(pid, p_obj);
                }
                let combined_label = match (&text, summary_bits.is_empty()) {
                    (Some(t), false) => format!("{} · {t}", summary_bits.join(" / ")),
                    (Some(t), true) => t.clone(),
                    (None, false) => summary_bits.join(" / "),
                    (None, true) => {
                        return Err(HubError::bad_request(
                            "empty_answer",
                            "답변 옵션을 고르거나 직접 입력하세요.",
                        )
                        .into());
                    }
                };
                let mut body = json!({
                    "parts": Value::Object(part_answers),
                    "label": combined_label,
                    "by": "console"
                });
                if let Some(t) = text {
                    body["text"] = json!(t);
                }
                state.db.answer_question(&qid.to_string(), body).await?;
                clear_keys.push(txt_key);
                clear_keys.push(format!("qtab:{qid}"));
                req.state.remove(&format!("qtab:{qid}"));
                format!("Q{qid} 답변을 보냈습니다.")
            } else {
                let opts = q.opts.as_ref().and_then(Value::as_array);
                let custom_only = req
                    .payload
                    .get("custom_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let choice = if custom_only {
                    None
                } else {
                    req.payload
                        .get("choice")
                        .and_then(Value::as_i64)
                        .or(q.rec)
                        .or_else(|| opts.filter(|a| !a.is_empty()).map(|_| 1))
                };
                let chosen_label = choice.and_then(|c| {
                    let idx = usize::try_from(c - 1).ok()?;
                    let opt = opts?.get(idx)?;
                    opt.as_str()
                        .map(str::to_string)
                        .or_else(|| opt.get("label").and_then(Value::as_str).map(str::to_string))
                        .or_else(|| opt.get("text").and_then(Value::as_str).map(str::to_string))
                });
                let label = text
                    .as_ref()
                    .map(|t| {
                        if custom_only && !t.starts_with("기타") {
                            format!("기타 — {t}")
                        } else {
                            t.clone()
                        }
                    })
                    .or(chosen_label)
                    .or_else(|| choice.map(|c| format!("{c}번")))
                    .unwrap_or_default();
                if label.is_empty() && choice.is_none() {
                    return Err(HubError::bad_request(
                        "empty_answer",
                        "답변 옵션을 고르거나 직접 입력하세요.",
                    )
                    .into());
                }
                let mut body = json!({
                    "choice": choice,
                    "label": label,
                    "by": "console"
                });
                if let Some(t) = text {
                    body["text"] = json!(t);
                }
                state.db.answer_question(&qid.to_string(), body).await?;
                clear_keys.push(txt_key);
                clear_keys.push(format!("qown_open:{qid}"));
                req.state.remove(&format!("qown_open:{qid}"));
                format!("Q{qid} 답변을 보냈습니다.")
            }
        }
        "create_role" => {
            const NEW: [&str; 8] = [
                "role_new_key",
                "role_new_name",
                "role_new_program",
                "role_new_model",
                "role_new_effort",
                "role_new_fallback",
                "role_new_duty",
                "role_new_prompt",
            ];
            let f = |k: &str| field_str(&req.fields, k).map(str::to_string);
            let key = f("role_new_key").unwrap_or_default().trim().to_string();
            let input = RoleInput {
                name: f("role_new_name"),
                program: f("role_new_program"),
                model: f("role_new_model"),
                effort: f("role_new_effort"),
                fallback: f("role_new_fallback"),
                duty: f("role_new_duty"),
                prompt: f("role_new_prompt"),
                ..Default::default()
            };
            upsert_role(&state, &key, input, true).await?;
            clear_keys.extend(NEW.iter().map(|k| k.to_string()));
            clear_keys.push("role_mode".into());
            req.state.remove("role_mode");
            req.state.insert("sel_role".into(), json!(key));
            set_state.insert("sel_role".into(), json!(key));
            let notice = format!("직무({key})를 만들었습니다. 4도구 동기화에서 미리보기 후 반영하세요.");
            state.ui_cache.write().await.last_saved_banner = Some(notice.clone());
            notice
        }
        "save_role" | "delete_role" => {
            let key = req
                .payload
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| HubError::bad_request("missing_role_key", "Missing role key"))?
                .to_string();
            let form_keys: Vec<String> = ["name", "program", "effort", "model", "fallback", "duty", "prompt"]
                .iter()
                .map(|f| format!("role_{f}:{key}"))
                .collect();
            let notice = if action_name == "delete_role" {
                delete_role(&state, &key).await?;
                clear_keys.push("sel_role".into());
                req.state.remove("sel_role");
                format!("직무({key})를 지웠습니다. 4도구 동기화에서 미리보기 후 반영하세요.")
            } else {
                let f = |n: &str| field_str(&req.fields, &format!("role_{n}:{key}")).map(str::to_string);
                let input = RoleInput {
                    name: f("name"),
                    program: f("program"),
                    model: f("model"),
                    effort: f("effort"),
                    fallback: f("fallback"),
                    duty: f("duty"),
                    prompt: f("prompt"),
                    ..Default::default()
                };
                upsert_role(&state, &key, input, false).await?;
                format!("역할 정책({key})을 저장했습니다. 4도구 동기화에서 미리보기 후 반영하세요.")
            };
            clear_keys.extend(form_keys);
            state.ui_cache.write().await.last_saved_banner = Some(notice.clone());
            notice
        }
        "save_baton" => {
            let mut baton: BatonPolicy =
                serde_json::from_value(read_policy_json(&state, "baton")?)
                    .map_err(HubError::Json)?;
            if let Some(raw) = field_str(&req.fields, "baton_retry") {
                let n: u64 = raw.trim().parse().map_err(|_| {
                    HubError::bad_request("invalid_number", "retryMinutes must be a positive integer")
                })?;
                baton.retry_minutes = n;
            }
            if let Some(raw) = field_str(&req.fields, "baton_fbh") {
                let n: u64 = raw.trim().parse().map_err(|_| {
                    HubError::bad_request("invalid_number", "fallbackHours must be a positive integer")
                })?;
                baton.fallback_hours = n;
            }
            if let Some(tpl) = field_str(&req.fields, "baton_tpl") {
                baton.switch_template = tpl.to_string();
            }
            let val = serde_json::to_value(&baton).map_err(HubError::Json)?;
            save_policy_doc(&state, "baton", val).await?;
            clear_keys.extend([
                "baton_retry".to_string(),
                "baton_fbh".to_string(),
                "baton_tpl".to_string(),
            ]);
            let notice = "바통 정책을 저장했습니다. 4도구 동기화에서 미리보기 후 반영하세요.".to_string();
            state.ui_cache.write().await.last_saved_banner = Some(notice.clone());
            notice
        }
        "save_programs" => {
            let mut progs: ProgramsPolicy =
                serde_json::from_value(read_policy_json(&state, "programs")?)
                    .map_err(HubError::Json)?;
            let mut prog_keys: Vec<String> = Vec::new();
            for (k, v) in progs.programs.iter_mut() {
                prog_keys.push(format!("prog_cmd:{k}"));
                if let Some(cmd_raw) = field_str(&req.fields, &format!("prog_cmd:{k}"))
                    && let Some(obj) = v.as_object_mut()
                {
                    let parts: Vec<Value> = cmd_raw
                        .split_whitespace()
                        .map(|s| Value::String(s.to_string()))
                        .collect();
                    obj.insert("command".into(), Value::Array(parts));
                }
            }
            let val = serde_json::to_value(&progs).map_err(HubError::Json)?;
            save_policy_doc(&state, "programs", val).await?;
            clear_keys.extend(prog_keys);
            let notice = "프로그램 정책을 저장했습니다. 4도구 동기화에서 미리보기 후 반영하세요.".to_string();
            state.ui_cache.write().await.last_saved_banner = Some(notice.clone());
            notice
        }
        "toggle_sync_target" => {
            let target = req
                .payload
                .get("target")
                .and_then(Value::as_str)
                .ok_or_else(|| HubError::bad_request("missing_target", "Missing target"))?;
            let enabled = req
                .payload
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| HubError::bad_request("missing_enabled", "Missing enabled"))?;
            let mut map = HashMap::new();
            map.insert(target.to_string(), enabled);
            update_local_config_targets(&state, &map).await?;
            format!("{target} 동기화를 {} 상태로 변경했습니다.", if enabled { "켜짐" } else { "꺼짐" })
        }
        "sync_dry_run" => {
            let rep = execute_sync(&state, "dry-run", None).await?;
            let total = rep.get("total").and_then(Value::as_i64).unwrap_or(0);
            let changed = rep.get("changedCount").and_then(Value::as_i64).unwrap_or(0);
            state.ui_cache.write().await.last_sync_report = Some(rep);
            format!("미리보기 완료: {total}개 중 {changed}개 변경 예정")
        }
        "sync_apply" => {
            let rep = execute_sync(&state, "apply", None).await?;
            let changed = rep.get("changedCount").and_then(Value::as_i64).unwrap_or(0);
            let bk = rep
                .get("backupRoot")
                .and_then(Value::as_str)
                .map(|b| format!(" · 백업 {b}"))
                .unwrap_or_default();
            format!("적용 완료: {changed}개 반영{bk}")
        }
        "sync_restore" => {
            let backup = req
                .payload
                .get("backup")
                .and_then(Value::as_str)
                .ok_or_else(|| HubError::bad_request("missing_backup", "Missing backup id"))?;
            let res = execute_sync_restore(&state, backup).await?;
            let cnt = res.get("restoredCount").and_then(Value::as_i64).unwrap_or(0);
            let bid = res.get("backupId").and_then(Value::as_str).unwrap_or(backup);
            format!("복원 완료: {cnt}개 파일 ({bid})")
        }
        "save_intro" => {
            let content = field_str(&req.fields, "policy_intro_content")
                .ok_or_else(|| HubError::bad_request("missing_content", "Missing intro content"))?;
            save_policy_intro(&state, content).await?;
            clear_keys.push("policy_intro_content".to_string());
            let notice = "부트 프롬프트(intro.md)를 저장했습니다. 4도구 동기화에서 미리보기 후 반영하세요.".to_string();
            state.ui_cache.write().await.last_saved_banner = Some(notice.clone());
            notice
        }
        "check_public" => {
            let mut rep = execute_check_public(&state).await?;
            let ok = rep.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let cnt = rep
                .get("findings")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            if let Some(findings) = rep.get_mut("findings").and_then(Value::as_array_mut) {
                for item in findings.iter_mut() {
                    if let Some(obj) = item.as_object_mut()
                        && let Some(raw_m) = obj.get("match").and_then(Value::as_str)
                    {
                        obj.insert("match".to_string(), Value::String(mask_finding_match(raw_m)));
                    }
                }
            }
            state.ui_cache.write().await.last_check_public = Some(rep);
            if ok {
                "공개 안전 검사 통과 (0 findings)".to_string()
            } else {
                format!("공개 안전 검사 발견 {cnt}건")
            }
        }
        "dismiss_saved" => {
            state.ui_cache.write().await.last_saved_banner = None;
            "알림을 닫았습니다.".to_string()
        }
        other => {
            return Err(HubError::bad_request(
                "unknown_ui_action",
                format!("Unsupported UI action: {other}"),
            )
            .into());
        }
    };

    let tab = normalize_tab(req.tab.as_deref());
    let viewport = normalize_viewport(req.viewport.as_deref());
    let runtime = normalize_runtime_opt(req.runtime.as_deref());
    let auth = auth_meta_for(&state, &headers);
    let tree = build_ui_tree(&state, tab, viewport, runtime, req.state, auth).await?;

    Ok(Json(UiActionResponse {
        ok: true,
        message,
        clear_keys,
        set_state,
        tree,
    }))
}
