use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::web::{SearchResult, WebEndpoints, WebError, ddg, serper};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchOptions {
    pub query: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub freshness: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub source: String,
    pub provider: String,
    pub count: usize,
    pub results: Vec<SearchResult>,
    pub events: Vec<String>,
}

pub(crate) async fn search(
    http: &reqwest::Client,
    options: SearchOptions,
    endpoints: &WebEndpoints,
    cancel: CancellationToken,
) -> Result<SearchResponse, WebError> {
    if options.query.trim().is_empty() {
        return Err(WebError::parse("query must not be empty"));
    }
    if options.max_results == 0 || options.max_results > 20 {
        return Err(WebError::parse("max_results must be between 1 and 20"));
    }
    let source = options.source.as_deref().unwrap_or("auto");
    if !matches!(source, "auto" | "google" | "ddg") {
        return Err(WebError::parse(format!(
            "unsupported source '{source}'; choose auto, google, or ddg"
        )));
    }
    if let Some(level) = options.freshness.as_deref()
        && !matches!(level, "day" | "week" | "month" | "year")
    {
        return Err(WebError::parse(
            "freshness must be one of day, week, month, year",
        ));
    }
    let serper_only = options.site.is_some() || options.freshness.is_some();
    let mut events = Vec::new();

    if source != "ddg" {
        match serper::search(http, &options, &endpoints.serper_search, cancel.clone()).await {
            Ok(results) => {
                return Ok(SearchResponse {
                    query: options.query,
                    source: source.to_string(),
                    provider: "serper".to_string(),
                    count: results.len(),
                    results,
                    events,
                });
            }
            Err(err) => {
                events.push(format!("[provider_error] serper: {err}"));
                if source == "google" || serper_only {
                    return Err(err);
                }
                events.push("[provider_fallback] serper -> ddg".to_string());
            }
        }
    }

    let results = ddg::search(http, &options, &endpoints.ddg_html, cancel).await?;
    Ok(SearchResponse {
        query: options.query,
        source: source.to_string(),
        provider: "ddg".to_string(),
        count: results.len(),
        results,
        events,
    })
}

fn default_max_results() -> usize {
    8
}
