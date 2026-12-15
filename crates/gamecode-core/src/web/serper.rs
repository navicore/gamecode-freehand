use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::web::{SearchOptions, WebError, clip, json_string, require_success, send_text};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub rank: usize,
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub provider: String,
}

pub(crate) async fn search(
    http: &reqwest::Client,
    options: &SearchOptions,
    endpoint: &str,
    cancel: CancellationToken,
) -> Result<Vec<SearchResult>, WebError> {
    let key = std::env::var("SERPER_API_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| WebError::auth("SERPER_API_KEY is not set"))?;

    let mut query = options.query.trim().to_string();
    if let Some(site) = options
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query.push_str(&format!(" site:{site}"));
    }
    let mut body = serde_json::Map::new();
    body.insert("q".into(), Value::String(query));
    body.insert("num".into(), json!(options.max_results));
    if let Some(level) = options.freshness.as_deref() {
        let tbs = match level {
            "day" => "qdr:d",
            "week" => "qdr:w",
            "month" => "qdr:m",
            "year" => "qdr:y",
            _ => unreachable!(),
        };
        body.insert("tbs".into(), Value::String(tbs.to_string()));
    }

    let response = send_text(
        http.post(endpoint)
            .header("X-API-KEY", key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&Value::Object(body)),
        cancel,
    )
    .await?;
    require_success(&response, true)?;

    let data: Value = serde_json::from_str(&response.body)
        .map_err(|_| WebError::parse("Serper returned invalid JSON"))?;
    let rows = match data.get("organic").and_then(Value::as_array) {
        Some(rows) => rows.clone(),
        None if data.get("searchParameters").is_some() => Vec::new(),
        None => return Err(WebError::parse("Serper result list is malformed")),
    };

    let mut results = Vec::new();
    for row in rows {
        let Some(raw_link) = json_string(&row, "link") else {
            continue;
        };
        let Some(url) = unwrap_search_link(&raw_link) else {
            continue;
        };
        let title = json_string(&row, "title")
            .map(|v| clip(&v, 500))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| url.clone());
        let snippet = json_string(&row, "snippet")
            .map(|v| clip(&v, 500))
            .unwrap_or_default();
        let date = json_string(&row, "date");
        results.push(SearchResult {
            rank: results.len() + 1,
            title,
            url,
            snippet,
            date,
            provider: "serper".to_string(),
        });
        if results.len() >= options.max_results {
            break;
        }
    }
    Ok(results)
}

fn unwrap_search_link(link: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(link).ok()?;
    let host = parsed.host_str().unwrap_or("");
    if !host.contains("google.") {
        return Some(link.to_string());
    }
    if parsed.path() == "/url" {
        if let Some(target) = parsed
            .query_pairs()
            .find(|(k, _)| k == "q" || k == "url")
            .map(|(_, v)| v.into_owned())
            && (target.starts_with("http://") || target.starts_with("https://"))
        {
            return Some(target);
        }
        return None;
    }
    if parsed.path() == "/goto" {
        return None;
    }
    Some(link.to_string())
}
