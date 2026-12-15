mod ddg;
mod fetch;
mod html;
mod search;
mod serper;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use fetch::{FetchOptions, FetchResponse};
pub use search::{SearchOptions, SearchResponse};
pub use serper::SearchResult;

#[derive(Debug, Clone)]
pub struct WebError {
    pub kind: &'static str,
    pub message: String,
}

impl WebError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn auth(message: impl Into<String>) -> Self {
        Self::new("auth", message)
    }

    pub fn quota(message: impl Into<String>) -> Self {
        Self::new("quota", message)
    }

    pub fn blocked(message: impl Into<String>) -> Self {
        Self::new("blocked", message)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new("network", message)
    }

    pub fn parse(message: impl Into<String>) -> Self {
        Self::new("parse", message)
    }

    pub fn with_status(self, status: u16) -> Self {
        Self::new(self.kind, format!("{status}: {}", self.message))
    }
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for WebError {}

#[derive(Debug, Clone)]
pub struct WebEndpoints {
    pub serper_search: String,
    pub ddg_html: String,
    pub jina_reader: String,
}

impl Default for WebEndpoints {
    fn default() -> Self {
        Self {
            serper_search: "https://google.serper.dev/search".to_string(),
            ddg_html: "https://html.duckduckgo.com/html/".to_string(),
            jina_reader: "https://r.jina.ai/".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WebClient {
    http: Option<reqwest::Client>,
    endpoints: WebEndpoints,
}

impl WebClient {
    pub fn new() -> Result<Self, WebError> {
        Self::with_endpoints(WebEndpoints::default())
    }

    pub fn with_endpoints(endpoints: WebEndpoints) -> Result<Self, WebError> {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .user_agent("gc-web/0.1")
            .build()
            .map_err(|e| WebError::network(format!("failed to create HTTP client: {e}")))?;
        Ok(Self {
            http: Some(http),
            endpoints,
        })
    }

    pub async fn search(
        &self,
        options: SearchOptions,
        cancel: CancellationToken,
    ) -> Result<SearchResponse, WebError> {
        search::search(self.http()?, options, &self.endpoints, cancel).await
    }

    pub async fn fetch(
        &self,
        options: FetchOptions,
        cancel: CancellationToken,
    ) -> Result<FetchResponse, WebError> {
        fetch::fetch(self.http()?, options, &self.endpoints.jina_reader, cancel).await
    }

    fn http(&self) -> Result<&reqwest::Client, WebError> {
        self.http
            .as_ref()
            .ok_or_else(|| WebError::network("web client is not initialized"))
    }
}

pub(crate) struct TextResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

pub(crate) async fn send_text(
    request: reqwest::RequestBuilder,
    cancel: CancellationToken,
) -> Result<TextResponse, WebError> {
    let response = tokio::select! {
        result = request.send() => result.map_err(|e| WebError::network(e.to_string()))?,
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "request cancelled")),
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = tokio::select! {
        result = response.text() => result.map_err(|e| WebError::network(e.to_string()))?,
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "request cancelled")),
    };
    Ok(TextResponse {
        status,
        content_type,
        body,
    })
}

pub(crate) fn require_success(response: &TextResponse, keyed: bool) -> Result<(), WebError> {
    let status = response.status;
    if (200..300).contains(&status) {
        if html::challenge_signature(&response.body, status).is_some() {
            return Err(WebError::blocked("bot mitigation challenge page").with_status(status));
        }
        return Ok(());
    }
    match status {
        401 | 403 => {
            if keyed {
                Err(WebError::auth("authentication failed").with_status(status))
            } else {
                Err(WebError::blocked("access blocked").with_status(status))
            }
        }
        402 | 429 => {
            if keyed {
                Err(WebError::quota("quota exhausted or rate limited").with_status(status))
            } else {
                Err(WebError::blocked("rate limited").with_status(status))
            }
        }
        503 => Err(WebError::blocked("service unavailable").with_status(status)),
        _ => Err(WebError::network("HTTP request failed").with_status(status)),
    }
}

pub(crate) fn clip(value: &str, max_chars: usize) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        normalized
    } else {
        format!(
            "{}…",
            normalized
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

pub(crate) fn json_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}
