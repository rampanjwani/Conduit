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

pub struct AgyProvider {
    bin: PathBuf,
}

impl AgyProvider {
    pub fn new() -> Self {
        let local_agy = dirs::data_local_dir()
            .map(|d| d.join("agy").join("bin").join("agy.exe"))
            .filter(|p| p.exists());
        let bin = local_agy.unwrap_or_else(|| PathBuf::from("agy"));
        Self { bin }
    }
}

#[async_trait]
impl AgentProvider for AgyProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Antigravity
    }

    fn is_available(&self) -> bool {
        self.bin.exists() || std::process::Command::new(&self.bin).arg("--help").output().is_ok()
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let output = Command::new(&self.bin).arg("models").output().await?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut models = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("Fetching") {
                continue;
            }
            if let Some((id, name)) = trimmed.split_once('\t') {
                models.push(ModelInfo {
                    id: id.trim().to_string(),
                    display_name: name.trim().to_string(),
                    provider: ProviderKind::Antigravity,
                });
            } else {
                models.push(ModelInfo {
                    id: trimmed.to_string(),
                    display_name: trimmed.to_string(),
                    provider: ProviderKind::Antigravity,
                });
            }
        }
        if models.is_empty() {
            models.push(ModelInfo {
                id: "gemini-4-hydrogen-medium".to_string(),
                display_name: "Gemini 4 Hydrogen (Medium)".to_string(),
                provider: ProviderKind::Antigravity,
            });
        }
        Ok(models)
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
        cmd.args(["--output-format", "stream-json"]);

        if let Some(model) = &req.model {
            cmd.args(["--model", model]);
        }
        if let Some(conv) = &req.native_session_id {
            cmd.args(["--conversation", conv]);
        }
        // Attach prompt directly to -p=... so flags aren't consumed as the prompt.
        cmd.arg(format!("-p={}", req.prompt));

        let mut emitted_any = false;
        stream_process(cmd, tx, cancel_rx, move |line, tx| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(sid) =
                    extract_first_str(&val, &["conversation_id", "session_id", "conversationId"])
                {
                    let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                }

                let event = val.get("event").and_then(|v| v.as_str()).unwrap_or("");
                match event {
                    "step_update" => {
                        if let Some(su) = val.get("step_update") {
                            if let Some(sid) = su.get("conversation_id").and_then(|v| v.as_str()) {
                                let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                            }
                            if let Some(delta) = su.get("text_delta").and_then(|v| v.as_str()) {
                                if !delta.is_empty() {
                                    emitted_any = true;
                                    let _ = tx.send(StreamEvent::TextDelta(delta.to_string()));
                                }
                            } else if su.get("state").and_then(|v| v.as_str()) == Some("ACTIVE") {
                                if let Some(stype) = su.get("step_type").and_then(|v| v.as_str()) {
                                    if stype != "user_input" && stype != "agent_response" {
                                        let _ = tx.send(StreamEvent::ToolNote(format!("agy: {stype}")));
                                    }
                                }
                            }
                        }
                    }
                    "result" => {
                        if let Some(res) = val.get("result") {
                            if let Some(sid) = res.get("conversation_id").and_then(|v| v.as_str()) {
                                let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                            }
                            let status = res.get("status").and_then(|v| v.as_str()).unwrap_or("");
                            if status != "SUCCESS" && !status.is_empty() {
                                let msg = res
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(status);
                                if is_rate_limit_error(msg) {
                                    let _ = tx.send(StreamEvent::RateLimited(msg.to_string()));
                                } else {
                                    let _ = tx.send(StreamEvent::Error(msg.to_string()));
                                }
                            } else if !emitted_any {
                                if let Some(text) = res.get("response").and_then(|v| v.as_str()) {
                                    emitted_any = true;
                                    let _ = tx.send(StreamEvent::TextDelta(text.to_string()));
                                }
                            }
                        }
                    }
                    "error" => {
                        let msg = extract_first_str(&val, &["message", "error"]).unwrap_or(trimmed);
                        if is_rate_limit_error(msg) {
                            let _ = tx.send(StreamEvent::RateLimited(msg.to_string()));
                        } else {
                            let _ = tx.send(StreamEvent::Error(msg.to_string()));
                        }
                    }
                    _ => {}
                }
            } else if is_rate_limit_error(trimmed) {
                let _ = tx.send(StreamEvent::RateLimited(trimmed.to_string()));
            } else {
                emitted_any = true;
                let _ = tx.send(StreamEvent::TextDelta(format!("{trimmed}\n")));
            }
        })
        .await
    }
}
