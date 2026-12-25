use crate::handoff::is_rate_limit_error;
use crate::providers::{
    extract_first_str, parse_usage_value, stream_process, AgentProvider, TurnRequest,
};
use crate::types::{ModelInfo, ProviderKind, StreamEvent};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch, Mutex};

pub struct OpenCodeProvider {
    bin_path: PathBuf,
    use_cmd_wrapper: bool,
    warm_server: Arc<Mutex<Option<(u16, Child)>>>,
}

impl OpenCodeProvider {
    pub fn new() -> Self {
        let native_exe = dirs::config_dir()
            .map(|d| {
                d.join("npm")
                    .join("node_modules")
                    .join("@opencode")
                    .join("cli")
                    .join("bin")
                    .join("opencode.exe")
            })
            .filter(|p| p.exists());

        if let Some(exe) = native_exe {
            return Self {
                bin_path: exe,
                use_cmd_wrapper: false,
                warm_server: Arc::new(Mutex::new(None)),
            };
        }

        let npm_cmd = dirs::config_dir()
            .map(|d| d.join("npm").join("opencode.cmd"))
            .filter(|p| p.exists());
        if let Some(cmd) = npm_cmd {
            return Self {
                bin_path: cmd,
                use_cmd_wrapper: cfg!(windows),
                warm_server: Arc::new(Mutex::new(None)),
            };
        }

        Self {
            bin_path: PathBuf::from("opencode"),
            use_cmd_wrapper: false,
            warm_server: Arc::new(Mutex::new(None)),
        }
    }

    async fn ensure_warm_server(&self, workspace: &std::path::Path) -> Option<String> {
        let mut guard = self.warm_server.lock().await;
        if let Some((port, child)) = guard.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                return Some(format!("http://127.0.0.1:{port}"));
            }
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
        let port = listener.local_addr().ok()?.port();
        drop(listener);

        let mut cmd = self.base_command();
        cmd.current_dir(workspace);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.args(["serve", "--port", &port.to_string()]);
        let child = cmd.spawn().ok()?;
        *guard = Some((port, child));
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        Some(format!("http://127.0.0.1:{port}"))
    }

    fn base_command(&self) -> Command {
        if self.use_cmd_wrapper {
            let mut c = Command::new("cmd");
            c.args(["/C", &self.bin_path.to_string_lossy()]);
            c
        } else {
            Command::new(&self.bin_path)
        }
    }
}

#[async_trait]
impl AgentProvider for OpenCodeProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenCode
    }

    fn is_available(&self) -> bool {
        self.bin_path.exists()
            || std::process::Command::new(&self.bin_path)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let mut cmd = self.base_command();
        cmd.arg("models");
        let output = cmd.output().await?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut models = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            models.push(ModelInfo {
                id: trimmed.to_string(),
                display_name: trimmed.to_string(),
                provider: ProviderKind::OpenCode,
            });
        }
        if models.is_empty() {
            models.push(ModelInfo {
                id: "opencode/big-pickle".to_string(),
                display_name: "opencode/big-pickle".to_string(),
                provider: ProviderKind::OpenCode,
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
        let mut cmd = self.base_command();
        cmd.current_dir(&req.workspace);
        cmd.stdin(Stdio::null());
        cmd.args(["run", "--format", "json"]);

        if req.use_warm {
            if let Some(url) = self.ensure_warm_server(&req.workspace).await {
                cmd.args(["--server", &url]);
            }
        }
        if !req.safe_mode {
            cmd.arg("--auto");
        }

        if let Some(model) = &req.model {
            cmd.args(["-m", model]);
        }
        if let Some(sid) = &req.native_session_id {
            cmd.args(["-s", sid]);
        }
        for att in &req.attachments {
            cmd.args(["-f", &att.path]);
        }
        cmd.arg("--");
        cmd.arg(&req.prompt);

        stream_process(cmd, tx, cancel_rx, move |line, tx| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(sid) = extract_first_str(&val, &["sessionID", "session_id"]) {
                    let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                }

                let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if event_type == "error" {
                    let msg = val
                        .get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(|v| v.as_str())
                        .unwrap_or(trimmed);
                    if is_rate_limit_error(msg) {
                        let _ = tx.send(StreamEvent::RateLimited(msg.to_string()));
                    } else {
                        let _ = tx.send(StreamEvent::Error(msg.to_string()));
                    }
                    return;
                }

                if event_type == "step_start" || event_type == "reasoning" {
                    let _ = tx.send(StreamEvent::ToolNote("Thinking...".to_string()));
                } else if event_type == "text" {
                    if let Some(text) = val
                        .get("part")
                        .and_then(|p| p.get("text"))
                        .and_then(|v| v.as_str())
                        .or_else(|| extract_first_str(&val, &["text", "content"]))
                    {
                        let _ = tx.send(StreamEvent::TextDelta(text.to_string()));
                    }
                } else if event_type == "tool_use" {
                    if let Some(part) = val.get("part") {
                        let tool = part
                            .get("tool")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool");
                        let detail = part
                            .get("state")
                            .and_then(|s| s.get("input"))
                            .and_then(|inp| {
                                extract_first_str(
                                    inp,
                                    &["filePath", "path", "command", "pattern", "query", "url"],
                                )
                            })
                            .unwrap_or("");
                        let friendly = match tool {
                            "read" => {
                                if detail.is_empty() { "Reading file...".into() } else { format!("Reading {detail}") }
                            }
                            "edit" | "write" => {
                                if detail.is_empty() { "Editing file...".into() } else { format!("Editing {detail}") }
                            }
                            "bash" => {
                                if detail.is_empty() { "Running command...".into() } else { format!("Running: {detail}") }
                            }
                            "grep" | "glob" => {
                                if detail.is_empty() { "Searching files...".into() } else { format!("Searching: {detail}") }
                            }
                            _ => {
                                if detail.is_empty() {
                                    format!("Running {tool}...")
                                } else {
                                    format!("{tool}: {detail}")
                                }
                            }
                        };
                        let _ = tx.send(StreamEvent::ToolNote(friendly));
                    }
                } else if event_type == "step_finish" {
                    if let Some(part) = val.get("part") {
                        if let Some(usage) = part.get("tokens").and_then(parse_usage_value) {
                            let _ = tx.send(StreamEvent::Usage(usage));
                        }
                    } else if let Some(usage) = val.get("usage").and_then(parse_usage_value) {
                        let _ = tx.send(StreamEvent::Usage(usage));
                    }
                }
            } else if is_rate_limit_error(trimmed) {
                let _ = tx.send(StreamEvent::RateLimited(trimmed.to_string()));
            } else {
                let _ = tx.send(StreamEvent::TextDelta(format!("{trimmed}\n")));
            }
        })
        .await
    }
}
