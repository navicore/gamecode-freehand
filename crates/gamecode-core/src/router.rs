use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::ask::{self, AskRequest};
use crate::config::Config;
use crate::provider::ChatClient;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouterConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Profile used to classify the initial prompt (e.g. a local Ollama model or `flash`).
    #[serde(default)]
    pub profile: Option<String>,
    /// Candidate session profiles the router may choose from (defaults to all configured profiles).
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// Pick a session profile before creating/locking a new session.
/// Falls back cleanly to `config.default_profile` on any error or unrecognized reply.
pub async fn select_profile<C: ChatClient + ?Sized>(
    config: &Config,
    client: &C,
    initial_prompt: &str,
    cancel: CancellationToken,
) -> String {
    if !config.router.enabled || initial_prompt.trim().is_empty() {
        return config.default_profile.clone();
    }

    let candidates: Vec<String> = if config.router.candidates.is_empty() {
        config.profiles.keys().cloned().collect()
    } else {
        config
            .router
            .candidates
            .iter()
            .filter(|c| config.profiles.contains_key(*c))
            .cloned()
            .collect()
    };
    if candidates.len() <= 1 {
        return candidates
            .into_iter()
            .next()
            .unwrap_or_else(|| config.default_profile.clone());
    }

    let router_profile = config
        .router
        .profile
        .clone()
        .filter(|p| config.profiles.contains_key(p))
        .unwrap_or_else(|| config.default_profile.clone());

    let list_desc: Vec<String> = candidates
        .iter()
        .filter_map(|name| {
            config
                .profiles
                .get(name)
                .map(|p| format!("- {name} ({})", p.model))
        })
        .collect();

    let system = format!(
        "You route coding tasks to the best model profile. Reply with ONLY the exact profile name \
         from the list below—no explanation, no punctuation.\nCandidates:\n{}",
        list_desc.join("\n")
    );
    let snippet: String = initial_prompt.chars().take(1_500).collect();

    let req = AskRequest {
        profile: Some(router_profile),
        prompt: snippet,
        system: Some(system),
    };

    match ask::ask_profile(config, client, req, cancel).await {
        Ok(resp) => match_candidate(&resp.reply, &candidates)
            .unwrap_or_else(|| config.default_profile.clone()),
        Err(_) => config.default_profile.clone(),
    }
}

fn match_candidate(reply: &str, candidates: &[String]) -> Option<String> {
    let cleaned = reply
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '.' | ' ' | '\n' | '\r'));
    let lower = cleaned.to_ascii_lowercase();
    if let Some(exact) = candidates.iter().find(|c| c.to_ascii_lowercase() == lower) {
        return Some(exact.clone());
    }
    for token in lower.split_whitespace() {
        let tok = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if let Some(hit) = candidates.iter().find(|c| c.to_ascii_lowercase() == tok) {
            return Some(hit.clone());
        }
    }
    None
}
