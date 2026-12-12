pub mod sse;
pub mod wire;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::ApiError;
use crate::events::AgentEvent;
use crate::provider::sse::SseAccumulator;
use crate::provider::wire::{build_request_body, parse_json_response};

pub use wire::{ChatRequest, ChatResponse, Usage};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait ChatClient: Send + Sync {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
        events: &'a mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>>;
}

#[derive(Clone)]
pub struct OpenAIChatClient {
    http: reqwest::Client,
    stall_timeout: Duration,
}

impl OpenAIChatClient {
    pub fn new(stall_timeout_s: u64) -> Result<Self, ApiError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| ApiError::network(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            http,
            stall_timeout: Duration::from_secs(stall_timeout_s),
        })
    }

    async fn send_inner(
        &self,
        req: &ChatRequest,
        events: &mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<ChatResponse, ApiError> {
        let url = format!(
            "{}/chat/completions",
            req.profile.base_url.trim_end_matches('/')
        );
        let headers = build_headers(req)?;
        let body = build_request_body(req);

        let send_fut = self.http.post(&url).headers(headers).json(&body).send();
        let mut resp = tokio::select! {
            res = send_fut => res.map_err(|e| ApiError::network(e.to_string()))?,
            _ = tokio::time::sleep(self.stall_timeout) => {
                return Err(ApiError::stalled(self.stall_timeout.as_secs()));
            }
            _ = cancel.cancelled() => return Err(ApiError::cancelled()),
        };

        let status = resp.status();
        let retry_after = parse_retry_after(resp.headers());
        if !status.is_success() {
            let text = read_text_bounded(resp, self.stall_timeout, cancel).await?;
            return Err(ApiError::http(status.as_u16(), text, retry_after));
        }

        let is_json = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/json"));

        if is_json {
            let text = read_text_bounded(resp, self.stall_timeout, cancel).await?;
            let data: Value = serde_json::from_str(&text)
                .map_err(|e| ApiError::stream(format!("invalid JSON reply: {e}")))?;
            return parse_json_response(&data);
        }

        let mut acc = SseAccumulator::default();
        loop {
            let next_chunk = tokio::select! {
                res = resp.chunk() => res.map_err(|e| ApiError::network(e.to_string()))?,
                _ = tokio::time::sleep(self.stall_timeout) => {
                    return Err(ApiError::stalled(self.stall_timeout.as_secs()));
                }
                _ = cancel.cancelled() => return Err(ApiError::cancelled()),
            };
            let Some(bytes) = next_chunk else { break };
            if acc.push_bytes(&bytes, events)? {
                break;
            }
        }
        acc.flush_trailing(events)?;
        Ok(acc.finish())
    }
}

impl ChatClient for OpenAIChatClient {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
        events: &'a mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatResponse, ApiError>> {
        Box::pin(self.send_inner(req, events, cancel))
    }
}

fn build_headers(req: &ChatRequest) -> Result<HeaderMap, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if !req.profile.api_key_env.trim().is_empty() {
        let key = req
            .profile
            .api_key()
            .map_err(|e| ApiError::http(401, e.to_string(), None))?;
        let val = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|e| ApiError::network(format!("invalid authorization header: {e}")))?;
        headers.insert(AUTHORIZATION, val);
    }
    for (k, v) in &req.profile.extra_headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| ApiError::network(format!("invalid header name '{k}': {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| ApiError::network(format!("invalid header value for '{k}': {e}")))?;
        headers.insert(name, val);
    }
    Ok(headers)
}

fn parse_retry_after(headers: &HeaderMap) -> Option<f64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|&n| n >= 0.0)
}

async fn read_text_bounded(
    resp: reqwest::Response,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<String, ApiError> {
    tokio::select! {
        res = resp.text() => res.map_err(|e| ApiError::network(e.to_string())),
        _ = tokio::time::sleep(timeout) => Err(ApiError::stalled(timeout.as_secs())),
        _ = cancel.cancelled() => Err(ApiError::cancelled()),
    }
}
