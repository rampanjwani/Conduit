use crate::handoff::is_rate_limit_error;
use crate::providers::{extract_first_str, stream_process, AgentProvider, TurnRequest};
use crate::types::{ModelInfo, ProviderKind, StreamEvent};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

pub struct CodexProvider {
    bin: PathBuf,
}

impl CodexProvider {
    pub fn new() -> Self {
        let winget_exe = dirs::data_local_dir().map(|d| {
            d.join("Microsoft")
                .join("WinGet")
                .join("Packages")
                .join("OpenAI.Codex_Microsoft.Winget.Source_8wekyb3d8bbwe")
                .join("codex-x86_64-pc-windows-msvc.exe")
        });
        let bin = winget_exe
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("codex"));
        Self { bin }
    }
}

#[async_trait]
impl AgentProvider for CodexProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Codex
    }

    fn is_available(&self) -> bool {
        self.bin.exists()
            || std::process::Command::new(&self.bin)
                .arg("--version")
                .output()
                .is_ok()
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let cache_path = dirs::home_dir().map(|h| h.join(".codex").join("models_cache.json"));
        if let Some(path) = cache_path {
            if let Ok(raw) = tokio::fs::read_to_string(&path).await {
                if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                    if let Some(arr) = val.get("models").and_then(|m| m.as_array()) {
                        let mut entries: Vec<(i64, ModelInfo)> = Vec::new();
                        for item in arr {
                            let visibility = item
                                .get("visibility")
                                .and_then(|v| v.as_str())
                                .unwrap_or("list");
                            if visibility == "hide" {
                                continue;
                            }
                            if let Some(slug) = item.get("slug").and_then(|v| v.as_str()) {
                                let name = item
                                    .get("display_name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(slug);
                                let priority = item
                                    .get("priority")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(999);
                                entries.push((
                                    priority,
                                    ModelInfo {
                                        id: slug.to_string(),
                                        display_name: name.to_string(),
                                        provider: ProviderKind::Codex,
                                    },
                                ));
                            }
                        }
                        if !entries.is_empty() {
                            entries.sort_by_key(|(prio, _)| *prio);
                            return Ok(entries.into_iter().map(|(_, m)| m).collect());
                        }
                    }
                }
            }
        }

        // Fallback if ~/.codex/models_cache.json is not present yet.
        let defaults = [
            ("gpt-6-luna", "GPT-6 Luna"),
            ("gpt-5.6-luna", "GPT-5.6 Luna"),
            ("o3", "OpenAI o3"),
            ("o4-mini", "OpenAI o4-mini"),
        ];
        Ok(defaults
            .into_iter()
            .map(|(id, name)| ModelInfo {
                id: id.to_string(),
                display_name: name.to_string(),
                provider: ProviderKind::Codex,
            })
            .collect())
    }

    async fn run_turn(
        &self,
        req: TurnRequest,
        tx: mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut cmd = Command::new(&self.bin);
        cmd.current_dir(&req.workspace);
        cmd.stdin(Stdio::null());
        cmd.arg("exec");

        if let Some(sid) = &req.native_session_id {
            cmd.args(["resume", sid]);
        } else {
            cmd.args(["-C", &req.workspace.to_string_lossy()]);
        }

        cmd.arg("--json");

        if let Some(model) = &req.model {
            cmd.args(["-m", model]);
        }

        cmd.arg("--");
        cmd.arg(&req.prompt);

        stream_process(cmd, tx, cancel_rx, move |line, tx| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(tid) = extract_first_str(&val, &["thread_id", "session_id", "id"]) {
                    if val.get("type").and_then(|v| v.as_str()) == Some("thread.started") {
                        let _ = tx.send(StreamEvent::NativeSessionId(tid.to_string()));
                    }
                }

                let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if event_type == "error" || event_type == "turn.failed" {
                    let msg = val
                        .get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(|v| v.as_str())
                        .or_else(|| extract_first_str(&val, &["message"]))
                        .unwrap_or(trimmed);
                    if is_rate_limit_error(msg) {
                        let _ = tx.send(StreamEvent::RateLimited(msg.to_string()));
                    } else {
                        let _ = tx.send(StreamEvent::Error(msg.to_string()));
                    }
                    return;
                }

                // Codex JSONL emits item.completed / item.updated with item.type == "agent_message"
                if let Some(item) = val.get("item") {
                    let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if item_type == "agent_message" && event_type == "item.completed" {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                            let _ = tx.send(StreamEvent::TextDelta(text.to_string()));
                        }
                    } else if item_type == "command_execution" && event_type == "item.started" {
                        if let Some(cmd_str) = item.get("command").and_then(|v| v.as_str()) {
                            let _ = tx.send(StreamEvent::ToolNote(format!("cmd: {cmd_str}")));
                        }
                    }
                } else if let Some(delta) = val.get("delta").and_then(|v| v.as_str()) {
                    let _ = tx.send(StreamEvent::TextDelta(delta.to_string()));
                }
            } else if is_rate_limit_error(trimmed) {
                let _ = tx.send(StreamEvent::RateLimited(trimmed.to_string()));
            }
        })
        .await
    }
}
