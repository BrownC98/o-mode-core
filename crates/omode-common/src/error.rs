use thiserror::Error;

#[derive(Debug, Error)]
pub enum CommonError {
    #[error("Local config not found: {0} (copy policy/local.example.json to ~/.o-mode/local.json)")]
    LocalConfigMissing(String),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON parse error at {path}: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("Policy invariant violation:\n- {0}")]
    PolicyViolation(String),
    #[error("Invalid runtime agent URI (expected herdr://, paseo://, loom://, or orca://[scope/]target): {0}")]
    InvalidRuntimeUri(String),
    #[error("Invalid todo liveness (expected active, errored, stalled, unreported_idle, waiting_human, queued, or completed): {0}")]
    InvalidLiveness(String),
}
