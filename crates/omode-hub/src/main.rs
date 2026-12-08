use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use omode_hub::{AppState, HubDb, build_router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing_subscriber::EnvFilter;

async fn run_healthcheck(port: u16) -> anyhow::Result<()> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .context("failed to connect to hub health endpoint")?;
    let req = format!(
        "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .context("malformed HTTP response")?;
    if !head.contains(" 200 ") {
        anyhow::bail!("healthcheck non-200: {head}");
    }
    let val: serde_json::Value = serde_json::from_str(body.trim())?;
    let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    let wal = val
        .get("journal_mode")
        .and_then(|v| v.as_str())
        .is_some_and(|m| m.eq_ignore_ascii_case("wal"));
    if !ok || !wal {
        anyhow::bail!("healthcheck failed: {body}");
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port: u16 = std::env::var("OMODE_HUB_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(47721);

    if std::env::args().any(|a| a == "--healthcheck") {
        return run_healthcheck(port).await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let host = std::env::var("OMODE_HUB_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let data_dir = std::env::var("OMODE_DATA_DIR").unwrap_or_else(|_| "/data".into());
    let db_path = std::env::var("OMODE_DB_PATH")
        .unwrap_or_else(|_| format!("{}/omode-hub.db", data_dir.trim_end_matches('/')));
    let token = std::env::var("OMODE_HUB_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let allow_unauth_non_loopback = std::env::var("OMODE_HUB_ALLOW_UNAUTH_NON_LOOPBACK")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let require_read_auth = std::env::var("OMODE_HUB_REQUIRE_READ_AUTH")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let policy_dir = std::env::var("OMODE_POLICY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("policy"));
    let roles_dir = std::env::var("OMODE_ROLES_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let repo_root = std::env::var("OMODE_CORE_ROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let local_config_path = std::env::var("OMODE_LOCAL_CONFIG")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    if !addr.ip().is_loopback() && token.is_none() && !allow_unauth_non_loopback {
        anyhow::bail!(
            "Refusing to bind unauthenticated omode-hub to non-loopback address {addr}. \
             Set OMODE_HUB_TOKEN, bind to 127.0.0.1, or set OMODE_HUB_ALLOW_UNAUTH_NON_LOOPBACK=1 \
             when protected by a host loopback port mapping."
        );
    }

    let db = HubDb::connect(&db_path).await?;
    let health = db.get_health(&data_dir, token.is_some()).await?;
    let mut state = AppState::new(db, data_dir, token.clone(), policy_dir)
        .with_require_read_auth(require_read_auth);
    if roles_dir.is_some() {
        state = state.with_roles_dir(roles_dir);
    }
    if repo_root.is_some() {
        state = state.with_repo_root(repo_root);
    }
    if local_config_path.is_some() {
        state = state.with_local_config_path(local_config_path);
    }

    let auth_mode = if token.is_some() {
        if require_read_auth {
            "bearer-strict"
        } else {
            "bearer-write-only"
        }
    } else if addr.ip().is_loopback() {
        "loopback"
    } else {
        "unauth-non-loopback"
    };

    let listener = TcpListener::bind(addr).await?;
    tracing::info!(
        %addr,
        db = %db_path,
        journal_mode = %health.journal_mode,
        schema = health.schema_version,
        auth = auth_mode,
        "omode-hub listening"
    );

    axum::serve(listener, build_router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("omode-hub stopped cleanly");
    Ok(())
}
