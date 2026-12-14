pub mod client;
pub mod config;
pub mod daemon;
pub mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::addons::ToolSpec;

pub use client::McpClient;
pub use config::{McpServerSpec, expand_env_vars, socket_path};

/// In-session MCP registry holding lazy-connected clients and cached tool schemas.
/// Keeps servers warm across repeated `codemode` calls within a session and terminates
/// stdio child processes cleanly on drop.
#[derive(Clone, Default)]
pub struct McpRegistry {
    specs: BTreeMap<String, McpServerSpec>,
    clients: Arc<RwLock<BTreeMap<String, Arc<Mutex<McpClient>>>>>,
    tools_cache: Arc<RwLock<BTreeMap<String, Vec<ToolSpec>>>>,
}

impl McpRegistry {
    pub fn new(specs: BTreeMap<String, McpServerSpec>) -> Self {
        Self {
            specs,
            clients: Arc::new(RwLock::new(BTreeMap::new())),
            tools_cache: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    pub fn has_server(&self, name: &str) -> bool {
        self.specs.contains_key(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.specs.keys().cloned().collect()
    }

    pub fn spec(&self, name: &str) -> Option<&McpServerSpec> {
        self.specs.get(name)
    }

    pub async fn cached_tool_names(&self, name: &str) -> Option<Vec<String>> {
        self.tools_cache
            .read()
            .await
            .get(name)
            .map(|list| list.iter().map(|t| t.name.clone()).collect())
    }

    pub async fn list_tools(
        &self,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<Vec<ToolSpec>, String> {
        if let Some(cached) = self.tools_cache.read().await.get(name).cloned() {
            return Ok(cached);
        }
        let client = self.get_or_connect(name, cancel.clone()).await?;
        let tools = client.lock().await.list_tools(cancel).await?;
        self.tools_cache
            .write()
            .await
            .insert(name.to_string(), tools.clone());
        Ok(tools)
    }

    pub async fn call_tool(
        &self,
        name: &str,
        tool: &str,
        arguments: Value,
        timeout: Option<Duration>,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let client = self.get_or_connect(name, cancel.clone()).await?;
        let mut guard = client.lock().await;
        if !guard.is_alive() {
            drop(guard);
            self.clients.write().await.remove(name);
            let fresh = self.get_or_connect(name, cancel.clone()).await?;
            return fresh
                .lock()
                .await
                .call_tool(tool, arguments, timeout, cancel)
                .await;
        }
        guard.call_tool(tool, arguments, timeout, cancel).await
    }

    async fn get_or_connect(
        &self,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<Arc<Mutex<McpClient>>, String> {
        if let Some(existing) = self.clients.read().await.get(name).cloned() {
            return Ok(existing);
        }
        let spec = self
            .specs
            .get(name)
            .ok_or_else(|| format!("unknown MCP server '{name}'"))?;
        let connected = Arc::new(Mutex::new(McpClient::connect(spec, cancel).await?));
        let mut map = self.clients.write().await;
        let entry = map
            .entry(name.to_string())
            .or_insert_with(|| connected.clone());
        Ok(entry.clone())
    }
}
