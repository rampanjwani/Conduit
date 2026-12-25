pub mod agy;
pub mod codex;
pub mod opencode;

use crate::handoff::is_rate_limit_error;
use crate::types::{Attachment, ModelInfo, ProviderKind, StreamEvent, UsageStats};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub prompt: String,
    pub model: Option<String>,
    pub workspace: PathBuf,
    pub native_session_id: Option<String>,
    pub attachments: Vec<Attachment>,
    pub safe_mode: bool,
    pub use_warm: bool,
    pub web_search: bool,
}

#[async_trait]
pub trait AgentProvider: Send + Sync {
    #[allow(dead_code)]
    fn kind(&self) -> ProviderKind;
    fn is_available(&self) -> bool;
    async fn list_models(&self) -> Result<Vec<ModelInfo>>;
    async fn run_turn(
        &self,
        req: TurnRequest,
        tx: mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<()>;
}

pub struct ProviderRegistry {
    providers: HashMap<ProviderKind, Arc<dyn AgentProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        let mut providers: HashMap<ProviderKind, Arc<dyn AgentProvider>> = HashMap::new();
        providers.insert(ProviderKind::Antigravity, Arc::new(agy::AgyProvider::new()));
        providers.insert(ProviderKind::Codex, Arc::new(codex::CodexProvider::new()));
        providers.insert(
            ProviderKind::OpenCode,
            Arc::new(opencode::OpenCodeProvider::new()),
        );
        Self { providers }
    }

    pub fn get(&self, kind: ProviderKind) -> Arc<dyn AgentProvider> {
        self.providers
            .get(&kind)
            .expect("all providers registered")
            .clone()
    }
}

/// Helper to stream stdout/stderr from a spawned CLI process with cancellation support.
pub async fn stream_process<FStdout>(
    mut cmd: Command,
    tx: mpsc::UnboundedSender<StreamEvent>,
    mut cancel_rx: watch::Receiver<bool>,
    mut on_stdout_line: FStdout,
) -> Result<()>
where
    FStdout: FnMut(&str, &mpsc::UnboundedSender<StreamEvent>) + Send + 'static,
{
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_err = tx.clone();
    let stderr_handle = tokio::spawn(async move {
        let mut collected = String::new();
        if let Some(err) = stderr {
            let mut reader = BufReader::new(err).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if !line.trim().is_empty() {
                    if is_rate_limit_error(&line) {
                        let _ = tx_err.send(StreamEvent::RateLimited(line.clone()));
                    }
                    if collected.len() < 4000 {
                        if !collected.is_empty() {
                            collected.push('\n');
                        }
                        collected.push_str(&line);
                    }
                }
            }
        }
        collected
    });

    let tx_out = tx.clone();
    let stdout_handle = tokio::spawn(async move {
        if let Some(out) = stdout {
            let mut reader = BufReader::new(out).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                on_stdout_line(&line, &tx_out);
            }
        }
    });

    let status = tokio::select! {
        res = child.wait() => res?,
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = tx.send(StreamEvent::Error("Cancelled by user.".to_string()));
                let _ = tx.send(StreamEvent::Done);
                return Ok(());
            }
            child.wait().await?
        }
    };

    let _ = stdout_handle.await;
    let stderr_text = stderr_handle.await.unwrap_or_default();

    if !status.success() {
        if is_rate_limit_error(&stderr_text) {
            let _ = tx.send(StreamEvent::RateLimited(stderr_text));
        } else if !stderr_text.is_empty() {
            let _ = tx.send(StreamEvent::Error(stderr_text));
        } else {
            let _ = tx.send(StreamEvent::Error(format!(
                "Process exited with status: {status}"
            )));
        }
    }

    let _ = tx.send(StreamEvent::Done);
    Ok(())
}

/// Extracts string at any of the candidate JSON pointer-like top-level or nested paths.
pub fn extract_first_str<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

pub fn parse_usage_value(val: &Value) -> Option<UsageStats> {
    let input_tokens = val
        .get("input_tokens")
        .or_else(|| val.get("input"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = val
        .get("output_tokens")
        .or_else(|| val.get("output"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_tokens = val
        .get("total_tokens")
        .or_else(|| val.get("total"))
        .and_then(|v| v.as_u64())
        .unwrap_or(input_tokens + output_tokens);
    let cost_usd = val
        .get("cost")
        .or_else(|| val.get("cost_usd"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    if input_tokens == 0 && output_tokens == 0 && total_tokens == 0 && cost_usd == 0.0 {
        None
    } else {
        Some(UsageStats {
            input_tokens,
            output_tokens,
            total_tokens,
            cost_usd,
        })
    }
}
