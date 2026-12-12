use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::error::CoreError;
use crate::provider::{ChatClient, ChatRequest, Usage};
use crate::transcript::Message;

#[derive(Debug, Clone, Deserialize)]
pub struct AskRequest {
    #[serde(default)]
    pub profile: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub system: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AskResponse {
    pub profile: String,
    pub model: String,
    pub reply: String,
    pub usage: Usage,
}

/// Run a one-shot, tool-free sidecar call against any configured profile in `config.toml`
/// without creating or mutating any session transcript.
pub async fn ask_profile<C: ChatClient + ?Sized>(
    config: &Config,
    client: &C,
    req: AskRequest,
    cancel: CancellationToken,
) -> Result<AskResponse, CoreError> {
    if req.prompt.trim().is_empty() {
        return Err(CoreError::Config("ask prompt cannot be empty".into()));
    }
    let (profile_name, profile) = config.profile(req.profile.as_deref())?;
    let system_prompt = req
        .system
        .unwrap_or_else(|| "You are a concise, accurate assistant.".to_string());

    let chat_req = ChatRequest {
        system_prompt,
        messages: vec![Message::user(req.prompt)],
        profile: profile.clone(),
        include_tools: false,
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    let resp = client.complete(&chat_req, &tx, cancel).await?;
    Ok(AskResponse {
        profile: profile_name,
        model: profile.model.clone(),
        reply: resp.reply,
        usage: resp.usage,
    })
}
