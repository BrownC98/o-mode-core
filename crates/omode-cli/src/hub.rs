use std::time::Duration;

use anyhow::{Result, bail};
use omode_common::{
    AgentResolveResponse, CrossViewResponse, HandoffRequest, HandoffResponse, HerdrStateSnapshot,
    HubStatusResponse, ImportResponse, RuntimeAgent, TodoProgressRequest, TodoWithIssue,
    TrackingOverview, UpsertAgentRequest,
};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub const DEFAULT_HUB_URL: &str = "http://127.0.0.1:47721";

fn build_query_path(base: &str, pairs: &[(&str, Option<&str>)]) -> String {
    let params: Vec<String> = pairs
        .iter()
        .filter_map(|(k, v)| {
            v.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("{k}={}", pct_encode(s)))
        })
        .collect();
    if params.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", params.join("&"))
    }
}

#[derive(Clone)]
pub struct HubClient {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
}

pub fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl HubClient {
    pub fn new(base_url: &str, token: Option<&str>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            http,
        })
    }

    pub async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.http.request(method, &url);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("Hub HTTP {}: {}", status.as_u16(), text);
        }
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn health(&self) -> Result<Value> {
        self.request(Method::GET, "/api/v1/health", None).await
    }

    pub async fn status(&self) -> Result<HubStatusResponse> {
        self.request(Method::GET, "/api/v1/status", None).await
    }

    pub async fn cross_view(
        &self,
        runtime: Option<&str>,
        status: Option<&str>,
        project: Option<&str>,
    ) -> Result<CrossViewResponse> {
        let path = build_query_path(
            "/api/v1/cross-view",
            &[("runtime", runtime), ("status", status), ("project", project)],
        );
        self.request(Method::GET, &path, None).await
    }

    pub async fn handoff(&self, req: &HandoffRequest) -> Result<HandoffResponse> {
        let body = serde_json::to_value(req)?;
        self.request(Method::POST, "/api/v1/handoff", Some(&body))
            .await
    }

    pub async fn tracking(
        &self,
        status: Option<&str>,
        stale_sec: Option<i64>,
    ) -> Result<TrackingOverview> {
        let stale_str = stale_sec.map(|v| v.to_string());
        let path = build_query_path(
            "/api/v1/tracking",
            &[("status", status), ("stale_sec", stale_str.as_deref())],
        );
        self.request(Method::GET, &path, None).await
    }

    pub async fn todo_progress(
        &self,
        issue_id: &str,
        todo_id: &str,
        req: &TodoProgressRequest,
    ) -> Result<TodoWithIssue> {
        let body = serde_json::to_value(req)?;
        self.request(
            Method::POST,
            &format!(
                "/api/v1/issues/{}/todos/{}/progress",
                pct_encode(issue_id),
                pct_encode(todo_id)
            ),
            Some(&body),
        )
        .await
    }

    pub async fn import_herdr_state(&self, snap: &HerdrStateSnapshot) -> Result<ImportResponse> {
        let val = serde_json::to_value(snap)?;
        self.request(Method::POST, "/api/v1/import/herdr-state", Some(&val))
            .await
    }

    pub async fn export_herdr_state(&self) -> Result<HerdrStateSnapshot> {
        self.request(Method::GET, "/api/v1/export/herdr-state", None)
            .await
    }

    pub async fn list_issues(&self, status: Option<&str>) -> Result<Value> {
        let path = match status {
            Some(s) => format!("/api/v1/issues?status={}", pct_encode(s)),
            None => "/api/v1/issues".into(),
        };
        self.request(Method::GET, &path, None).await
    }

    pub async fn get_issue(&self, id: &str) -> Result<Value> {
        self.request(
            Method::GET,
            &format!("/api/v1/issues/{}", pct_encode(id)),
            None,
        )
        .await
    }

    pub async fn create_issue(&self, title: &str, by: Option<&str>) -> Result<Value> {
        let body = json!({ "title": title, "by": by });
        self.request(Method::POST, "/api/v1/issues", Some(&body))
            .await
    }

    pub async fn update_issue_status(&self, id: &str, status: &str) -> Result<Value> {
        let body = json!({ "status": status });
        self.request(
            Method::PATCH,
            &format!("/api/v1/issues/{}", pct_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn add_todo(&self, issue_id: &str, text: &str, agent: Option<&str>) -> Result<Value> {
        let body = json!({ "text": text, "agent": agent });
        self.request(
            Method::POST,
            &format!("/api/v1/issues/{}/todos", pct_encode(issue_id)),
            Some(&body),
        )
        .await
    }

    pub async fn update_todo_state(&self, issue_id: &str, todo_id: &str, state: &str) -> Result<Value> {
        let body = json!({ "state": state });
        self.request(
            Method::PATCH,
            &format!(
                "/api/v1/issues/{}/todos/{}",
                pct_encode(issue_id),
                pct_encode(todo_id)
            ),
            Some(&body),
        )
        .await
    }

    pub async fn delete_todo(&self, issue_id: &str, todo_id: &str) -> Result<Value> {
        self.request(
            Method::DELETE,
            &format!(
                "/api/v1/issues/{}/todos/{}",
                pct_encode(issue_id),
                pct_encode(todo_id)
            ),
            None,
        )
        .await
    }

    pub async fn list_questions(&self, status: Option<&str>) -> Result<Value> {
        let path = match status {
            Some(s) => format!("/api/v1/questions?status={}", pct_encode(s)),
            None => "/api/v1/questions".into(),
        };
        self.request(Method::GET, &path, None).await
    }

    pub async fn create_question(
        &self,
        text: &str,
        from: Option<&str>,
        opts: Vec<String>,
        rec: Option<i64>,
    ) -> Result<Value> {
        let body = json!({ "text": text, "from": from, "opts": opts, "rec": rec });
        self.request(Method::POST, "/api/v1/questions", Some(&body))
            .await
    }

    pub async fn answer_question(&self, id: &str, text: &str, choice: Option<i64>) -> Result<Value> {
        let body = json!({ "text": text, "choice": choice });
        self.request(
            Method::POST,
            &format!("/api/v1/questions/{}/answer", pct_encode(id)),
            Some(&body),
        )
        .await
    }

    pub async fn list_docs(&self) -> Result<Value> {
        self.request(Method::GET, "/api/v1/docs", None).await
    }

    pub async fn get_doc(&self, id: &str) -> Result<Value> {
        self.request(
            Method::GET,
            &format!("/api/v1/docs/{}", pct_encode(id)),
            None,
        )
        .await
    }

    pub async fn list_agents(
        &self,
        runtime: Option<&str>,
        status: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value> {
        let path = build_query_path(
            "/api/v1/agents",
            &[("runtime", runtime), ("status", status), ("project", project)],
        );
        self.request(Method::GET, &path, None).await
    }

    pub async fn register_agent(&self, req: &UpsertAgentRequest) -> Result<RuntimeAgent> {
        let body = serde_json::to_value(req)?;
        self.request(Method::POST, "/api/v1/agents", Some(&body))
            .await
    }

    pub async fn resolve_agent(&self, uri: &str) -> Result<AgentResolveResponse> {
        let encoded = pct_encode(uri);
        self.request(Method::GET, &format!("/api/v1/agents/resolve?uri={encoded}"), None)
            .await
    }

    pub async fn delete_agent(&self, uri: &str) -> Result<Value> {
        self.request(
            Method::DELETE,
            &format!("/api/v1/agents?uri={}", pct_encode(uri)),
            None,
        )
        .await
    }
}
