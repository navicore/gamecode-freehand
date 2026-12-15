use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::web::html::{challenge_signature, html_to_text};
use crate::web::{WebError, require_success, send_text};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchOptions {
    pub url: String,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    #[serde(default)]
    pub proxy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchResponse {
    pub url: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_status: Option<u16>,
    pub content_type: String,
    pub truncated: bool,
    pub proxied: bool,
    pub proxy: String,
    pub text: String,
    pub events: Vec<String>,
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    options: FetchOptions,
    jina_reader: &str,
    cancel: CancellationToken,
) -> Result<FetchResponse, WebError> {
    let parsed = reqwest::Url::parse(&options.url)
        .map_err(|_| WebError::parse(format!("invalid URL: {}", options.url)))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(WebError::parse(format!(
            "web fetch supports only http/https URLs: {}",
            options.url
        )));
    }
    if options.max_chars == 0 {
        return Err(WebError::parse("max_chars must be at least 1"));
    }
    let proxy = options.proxy.as_deref().unwrap_or("auto");
    if !matches!(proxy, "auto" | "never" | "always") {
        return Err(WebError::parse("proxy must be auto, never, or always"));
    }

    let direct = if proxy == "always" {
        None
    } else {
        let response = send_text(http.get(parsed.clone()), cancel.clone()).await?;
        let trigger = challenge_signature(&response.body, response.status);
        if trigger.is_none() {
            require_success(&response, false)?;
            return Ok(format_response(
                ResponseParts {
                    url: options.url,
                    status: response.status,
                    origin_status: None,
                    content_type: response.content_type,
                    body: response.body,
                    proxy: proxy.to_string(),
                    proxied: false,
                    events: Vec::new(),
                },
                options.max_chars,
            ));
        }
        if proxy == "never" {
            return Err(WebError::blocked(format!(
                "web fetch blocked: {}; reader proxy disabled",
                trigger.unwrap_or_default()
            )));
        }
        Some((response.status, response.content_type))
    };

    let proxy_url = format!("{jina_reader}{parsed}");
    let response = send_text(http.get(proxy_url), cancel).await?;
    require_success(&response, false)?;
    let (origin_status, origin_type) = direct.unzip();
    Ok(format_response(
        ResponseParts {
            url: options.url,
            status: response.status,
            origin_status,
            content_type: origin_type.unwrap_or(response.content_type),
            body: response.body,
            proxy: proxy.to_string(),
            proxied: true,
            events: vec![format!(
                "[fetch_proxied] target URL forwarded to r.jina.ai: {parsed}"
            )],
        },
        options.max_chars,
    ))
}

struct ResponseParts {
    url: String,
    status: u16,
    origin_status: Option<u16>,
    content_type: String,
    body: String,
    proxy: String,
    proxied: bool,
    events: Vec<String>,
}

fn format_response(parts: ResponseParts, max_chars: usize) -> FetchResponse {
    let ResponseParts {
        url,
        status,
        origin_status,
        content_type,
        body,
        proxy,
        proxied,
        events,
    } = parts;
    let supported = ["html", "json", "text", "xml", "markdown", "javascript"]
        .iter()
        .any(|part| content_type.contains(part));
    let mut text = if supported {
        if content_type.contains("html") {
            html_to_text(&body)
        } else {
            body
        }
    } else {
        format!("Non-text content ({} bytes) — not extracted.", body.len())
    };
    let truncated = text.chars().count() > max_chars;
    if truncated {
        let kept: String = text.chars().take(max_chars).collect();
        let remaining = text.chars().count() - max_chars;
        text = format!("{kept}\n\n[truncated {remaining} additional characters]");
    }
    FetchResponse {
        url,
        status,
        origin_status,
        content_type,
        truncated,
        proxied,
        proxy,
        text,
        events,
    }
}

fn default_max_chars() -> usize {
    12_000
}
