use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("config file not found at {0}")]
    ConfigNotFound(PathBuf),

    #[error("invalid config: {0}")]
    Config(String),

    #[error("unknown profile '{0}'")]
    UnknownProfile(String),

    #[error("missing API key in environment variable '{0}'")]
    MissingApiKey(String),

    #[error("session '{0}' not found")]
    SessionNotFound(String),

    #[error("no previous session found for directory {0}")]
    NoSessionForCwd(PathBuf),

    #[error("ambiguous session prefix '{0}' matches multiple sessions")]
    AmbiguousSession(String),

    #[error(
        "session '{0}' is locked by profile '{1}' (model '{2}'); start a new session to use '{3}'"
    )]
    ProfileMismatch(String, String, String, String),

    #[error("session '{0}' is already running in another mfh process")]
    SessionBusy(String),

    #[error("cancelled")]
    Cancelled,

    #[error("api error: {0}")]
    Api(#[from] ApiError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("toml error: {0}")]
    Toml(#[from] toml::de::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiErrorKind {
    HttpStatus,
    Network,
    Stalled,
    StreamError,
    Cancelled,
}

#[derive(Debug, Clone, Error)]
#[error("HTTP {status} ({kind:?}): {body}")]
pub struct ApiError {
    pub kind: ApiErrorKind,
    pub status: u16,
    pub body: String,
    pub retry_after_s: Option<f64>,
}

impl ApiError {
    pub fn http(status: u16, body: String, retry_after_s: Option<f64>) -> Self {
        Self {
            kind: ApiErrorKind::HttpStatus,
            status,
            body,
            retry_after_s,
        }
    }

    pub fn network(msg: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Network,
            status: 0,
            body: msg.into(),
            retry_after_s: None,
        }
    }

    pub fn stalled(timeout_s: u64) -> Self {
        Self {
            kind: ApiErrorKind::Stalled,
            status: 0,
            body: format!("stream stalled for {timeout_s}s without receiving data"),
            retry_after_s: None,
        }
    }

    pub fn stream(body: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::StreamError,
            status: 200,
            body: body.into(),
            retry_after_s: None,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            kind: ApiErrorKind::Cancelled,
            status: 0,
            body: "request cancelled".to_string(),
            retry_after_s: None,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.kind == ApiErrorKind::Cancelled
    }

    pub fn is_retryable(&self) -> bool {
        match self.kind {
            ApiErrorKind::Network | ApiErrorKind::Stalled => true,
            ApiErrorKind::Cancelled | ApiErrorKind::StreamError => false,
            ApiErrorKind::HttpStatus => {
                matches!(self.status, 408 | 409 | 429 | 500..=599) && !self.is_non_retryable_body()
            }
        }
    }

    pub fn rejects_transcript_edit(&self) -> bool {
        matches!(self.status, 400 | 422) && !self.is_context_overflow()
    }

    pub fn is_context_overflow(&self) -> bool {
        let low = self.body.to_ascii_lowercase();
        low.contains("context_length_exceeded")
            || low.contains("context length")
            || low.contains("context window")
            || low.contains("maximum context")
            || low.contains("prompt is too long")
    }

    pub fn is_unpaired_tool_call(&self) -> bool {
        if self.status != 400 {
            return false;
        }
        let low = self.body.to_ascii_lowercase();
        (low.contains("tool_call") || low.contains("tool_use") || low.contains("tool call"))
            && (low.contains("missing")
                || low.contains("must be followed")
                || low.contains("without")
                || low.contains("unpaired")
                || low.contains("no tool output"))
    }

    fn is_non_retryable_body(&self) -> bool {
        let low = self.body.to_ascii_lowercase();
        low.contains("insufficient_quota")
            || low.contains("billing_hard_limit")
            || low.contains("invalid_api_key")
            || low.contains("authentication_error")
    }
}
