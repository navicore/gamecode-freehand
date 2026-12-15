use std::process::ExitCode;

use clap::Subcommand;
use gamecode_core::{CoreError, FetchOptions, SearchOptions, WebClient};
use tokio_util::sync::CancellationToken;

#[derive(Subcommand, Debug)]
pub enum WebAction {
    /// Search the web using Serper (with DDG fallback for source auto)
    Search {
        /// Search query
        query: String,
        /// Provider: auto, google, or ddg
        #[arg(long, default_value = "auto")]
        source: String,
        /// Maximum results (1-20)
        #[arg(long, default_value_t = 8)]
        max_results: usize,
        /// Restrict results with a Google site: filter (Serper only)
        #[arg(long)]
        site: Option<String>,
        /// Recent window: day, week, month, or year (Serper only)
        #[arg(long)]
        freshness: Option<String>,
    },
    /// Fetch a URL and return readable plain text
    Fetch {
        /// HTTP or HTTPS URL
        url: String,
        /// Maximum characters to return
        #[arg(long, default_value_t = 12_000)]
        max_chars: usize,
        /// Reader proxy policy: auto, never, or always
        #[arg(long, default_value = "auto")]
        proxy: String,
        /// Print the full structured JSON response
        #[arg(long)]
        json: bool,
    },
}

pub async fn run_web(action: WebAction) -> Result<ExitCode, CoreError> {
    let client = WebClient::new().map_err(|e| CoreError::Config(e.to_string()))?;
    match action {
        WebAction::Search {
            query,
            source,
            max_results,
            site,
            freshness,
        } => {
            let response = client
                .search(
                    SearchOptions {
                        query,
                        max_results,
                        source: Some(source),
                        site,
                        freshness,
                    },
                    CancellationToken::new(),
                )
                .await
                .map_err(|e| CoreError::Config(e.to_string()))?;
            println!("{}", serde_json::to_string_pretty(&response)?);
        }
        WebAction::Fetch {
            url,
            max_chars,
            proxy,
            json,
        } => {
            let response = client
                .fetch(
                    FetchOptions {
                        url,
                        max_chars,
                        proxy: Some(proxy),
                    },
                    CancellationToken::new(),
                )
                .await
                .map_err(|e| CoreError::Config(e.to_string()))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                println!("{}", response.text);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
