use std::time::Duration;

use anyhow::{Result, bail};
use omode_common::{HerdrStateSnapshot, ImportResponse};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub const DEFAULT_HUB_URL: &str = "http://127.0.0.1:47721";

#[derive(Clone)]
pub struct HubClient {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl HubClient {
    pub fn new(base_url: &str, token: Option<&str>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(str::to_string).filter(|s| !s.is_empty()),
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
            Some(s) => format!("/api/v1/issues?status={s}"),
            None => "/api/v1/issues".into(),
        };
        self.request(Method::GET, &path, None).await
    }

    pub async fn get_issue(&self, id: &str) -> Result<Value> {
        self.request(Method::GET, &format!("/api/v1/issues/{id}"), None)
            .await
    }

    pub async fn create_issue(&self, title: &str, by: Option<&str>) -> Result<Value> {
        let body = json!({ "title": title, "by": by });
        self.request(Method::POST, "/api/v1/issues", Some(&body))
            .await
    }

    pub async fn update_issue_status(&self, id: &str, status: &str) -> Result<Value> {
        let body = json!({ "status": status });
        self.request(Method::PATCH, &format!("/api/v1/issues/{id}"), Some(&body))
            .await
    }

    pub async fn add_todo(&self, issue_id: &str, text: &str, agent: Option<&str>) -> Result<Value> {
        let body = json!({ "text": text, "agent": agent });
        self.request(
            Method::POST,
            &format!("/api/v1/issues/{issue_id}/todos"),
            Some(&body),
        )
        .await
    }

    pub async fn update_todo_state(&self, issue_id: &str, todo_id: &str, state: &str) -> Result<Value> {
        let body = json!({ "state": state });
        self.request(
            Method::PATCH,
            &format!("/api/v1/issues/{issue_id}/todos/{todo_id}"),
            Some(&body),
        )
        .await
    }

    pub async fn delete_todo(&self, issue_id: &str, todo_id: &str) -> Result<Value> {
        self.request(
            Method::DELETE,
            &format!("/api/v1/issues/{issue_id}/todos/{todo_id}"),
            None,
        )
        .await
    }

    pub async fn list_questions(&self, status: Option<&str>) -> Result<Value> {
        let path = match status {
            Some(s) => format!("/api/v1/questions?status={s}"),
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
            &format!("/api/v1/questions/{id}/answer"),
            Some(&body),
        )
        .await
    }

    pub async fn list_docs(&self) -> Result<Value> {
        self.request(Method::GET, "/api/v1/docs", None).await
    }

    pub async fn get_doc(&self, id: &str) -> Result<Value> {
        self.request(Method::GET, &format!("/api/v1/docs/{id}"), None)
            .await
    }

    pub async fn list_agents(&self, runtime: Option<&str>, status: Option<&str>) -> Result<Value> {
        let mut params = Vec::new();
        if let Some(r) = runtime {
            params.push(format!("runtime={r}"));
        }
        if let Some(s) = status {
            params.push(format!("status={s}"));
        }
        let path = if params.is_empty() {
            "/api/v1/agents".into()
        } else {
            format!("/api/v1/agents?{}", params.join("&"))
        };
        self.request(Method::GET, &path, None).await
    }

    pub async fn register_agent(
        &self,
        uri: &str,
        role: Option<&str>,
        program: Option<&str>,
        status: Option<&str>,
    ) -> Result<Value> {
        let body = json!({
            "uri": uri,
            "role": role,
            "program": program,
            "status": status.unwrap_or("active"),
        });
        self.request(Method::POST, "/api/v1/agents", Some(&body))
            .await
    }

    pub async fn delete_agent(&self, uri: &str) -> Result<Value> {
        let encoded: String = uri
            .bytes()
            .flat_map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    vec![b as char]
                } else {
                    format!("%{b:02X}").chars().collect()
                }
            })
            .collect();
        self.request(Method::DELETE, &format!("/api/v1/agents?uri={encoded}"), None)
            .await
    }
}
