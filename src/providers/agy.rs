use crate::handoff::is_rate_limit_error;
use crate::providers::{
    extract_first_str, parse_usage_value, stream_process, AgentProvider, TurnRequest,
};
use crate::types::{ModelInfo, ProviderKind, StreamEvent};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch, Mutex};

struct WarmAgyProcess {
    model: Option<String>,
    workspace: PathBuf,
    conversation_id: Option<String>,
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
}

pub struct AgyProvider {
    bin: PathBuf,
    warm: Arc<Mutex<Option<WarmAgyProcess>>>,
}

impl AgyProvider {
    pub fn new() -> Self {
        let local_agy = dirs::data_local_dir()
            .map(|d| d.join("agy").join("bin").join("agy.exe"))
            .filter(|p| p.exists());
        let bin = local_agy.unwrap_or_else(|| PathBuf::from("agy"));
        Self {
            bin,
            warm: Arc::new(Mutex::new(None)),
        }
    }

    fn handle_agy_json_line(line: &str, tx: &mpsc::UnboundedSender<StreamEvent>, emitted_any: &mut bool) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(sid) =
                extract_first_str(&val, &["conversation_id", "session_id", "conversationId"])
            {
                let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
            }

            let event = val.get("event").and_then(|v| v.as_str()).unwrap_or("");
            match event {
                "init" => {
                    let _ = tx.send(StreamEvent::ToolNote("Thinking...".to_string()));
                }
                "step_update" => {
                    if let Some(su) = val.get("step_update") {
                        if let Some(sid) = su.get("conversation_id").and_then(|v| v.as_str()) {
                            let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                        }
                        let stype = su.get("step_type").and_then(|v| v.as_str()).unwrap_or("");
                        let state = su.get("state").and_then(|v| v.as_str()).unwrap_or("");
                        let tool_name = su.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
                        let tool_params = su
                            .get("tool_info")
                            .and_then(|ti| ti.get("parameters"));

                        if state == "ERROR" {
                            if let Some(err_msg) = su
                                .get("tool_info")
                                .and_then(|ti| ti.get("error"))
                                .and_then(|e| e.get("message"))
                                .and_then(|v| v.as_str())
                            {
                                let _ = tx.send(StreamEvent::Error(err_msg.to_string()));
                            }
                        } else if let Some(delta) = su.get("text_delta").and_then(|v| v.as_str()) {
                            if !delta.is_empty() {
                                if stype.contains("thought") || stype.contains("thinking") {
                                    let _ = tx.send(StreamEvent::ToolNote("Thinking...".to_string()));
                                } else {
                                    *emitted_any = true;
                                    let _ = tx.send(StreamEvent::TextDelta(delta.to_string()));
                                }
                            }
                        } else if state == "ACTIVE" && !stype.is_empty() && stype != "user_input" {
                            let effective = if !tool_name.is_empty() { tool_name } else { stype };
                            let detail = tool_params
                                .and_then(|p| {
                                    extract_first_str(
                                        p,
                                        &[
                                            "ToolName",
                                            "Path",
                                            "file_path",
                                            "path",
                                            "AbsolutePath",
                                            "TargetFile",
                                            "CommandLine",
                                            "command",
                                            "Query",
                                            "query",
                                            "Url",
                                            "url",
                                        ],
                                    )
                                })
                                .or_else(|| {
                                    extract_first_str(
                                        su,
                                        &[
                                            "file_path",
                                            "path",
                                            "AbsolutePath",
                                            "TargetFile",
                                            "command",
                                            "CommandLine",
                                            "query",
                                            "Query",
                                            "url",
                                            "Url",
                                        ],
                                    )
                                })
                                .unwrap_or("");

                            let friendly = match effective {
                                s if s.contains("thought") || s.contains("thinking") => {
                                    "Thinking...".to_string()
                                }
                                "agent_response" => "Writing response...".to_string(),
                                "call_mcp_tool" => {
                                    let srv = tool_params
                                        .and_then(|p| p.get("ServerName"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("mcp");
                                    if detail.is_empty() {
                                        format!("MCP: {srv}")
                                    } else {
                                        format!("MCP: {srv}/{detail}")
                                    }
                                }
                                "view_file" | "read_file" | "read_resource" => {
                                    if detail.is_empty() {
                                        "Reading file...".into()
                                    } else {
                                        format!("Reading {detail}")
                                    }
                                }
                                "replace_file_content"
                                | "multi_replace_file_content"
                                | "edit_file"
                                | "write_to_file"
                                | "write_file" => {
                                    if detail.is_empty() {
                                        "Editing file...".into()
                                    } else {
                                        format!("Editing {detail}")
                                    }
                                }
                                "run_command" => {
                                    if detail.is_empty() {
                                        "Running command...".into()
                                    } else {
                                        format!("Running: {detail}")
                                    }
                                }
                                "grep_search" | "find_by_name" | "list_dir" => {
                                    if detail.is_empty() {
                                        "Searching workspace...".into()
                                    } else {
                                        format!("Searching: {detail}")
                                    }
                                }
                                "search_web" | "read_url_content" => {
                                    if detail.is_empty() {
                                        "Searching web...".into()
                                    } else {
                                        format!("Web: {detail}")
                                    }
                                }
                                other => {
                                    if detail.is_empty() {
                                        format!("Running {other}...")
                                    } else {
                                        format!("{other}: {detail}")
                                    }
                                }
                            };
                            let _ = tx.send(StreamEvent::ToolNote(friendly));
                        }
                    }
                }
                "result" => {
                    if let Some(res) = val.get("result") {
                        if let Some(sid) = res.get("conversation_id").and_then(|v| v.as_str()) {
                            let _ = tx.send(StreamEvent::NativeSessionId(sid.to_string()));
                        }
                        if let Some(usage) = res.get("usage").and_then(parse_usage_value) {
                            let _ = tx.send(StreamEvent::Usage(usage));
                        }
                        let status = res.get("status").and_then(|v| v.as_str()).unwrap_or("");
                        if status != "SUCCESS" && !status.is_empty() {
                            let msg = res.get("error").and_then(|v| v.as_str()).unwrap_or(status);
                            if is_rate_limit_error(msg) {
                                let _ = tx.send(StreamEvent::RateLimited(msg.to_string()));
                            } else {
                                let _ = tx.send(StreamEvent::Error(msg.to_string()));
                            }
                        } else if !*emitted_any {
                            if let Some(text) = res.get("response").and_then(|v| v.as_str()) {
                                if !text.is_empty() {
                                    *emitted_any = true;
                                    let _ = tx.send(StreamEvent::TextDelta(text.to_string()));
                                }
                            }
                            if !*emitted_any {
                                if let Some(denied) = res
                                    .get("denied_actions")
                                    .and_then(|v| v.as_array())
                                    .filter(|a| !a.is_empty())
                                {
                                    let names: Vec<&str> = denied
                                        .iter()
                                        .filter_map(|d| d.get("action").and_then(|v| v.as_str()))
                                        .collect();
                                    let _ = tx.send(StreamEvent::Error(format!(
                                        "Antigravity denied headless tool permission for: {}. Disable /safemode or allow in ~/.gemini/antigravity/settings.json.",
                                        names.join(", ")
                                    )));
                                }
                            }
                        }
                    }
                    return true;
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
            *emitted_any = true;
            let _ = tx.send(StreamEvent::TextDelta(format!("{trimmed}\n")));
        }
        false
    }

    async fn try_warm_turn(
        &self,
        req: &TurnRequest,
        prompt_with_attachments: &str,
        tx: &mpsc::UnboundedSender<StreamEvent>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Option<Result<()>> {
        if !req.use_warm || !req.attachments.is_empty() {
            return None;
        }

        let mut guard = self.warm.lock().await;
        let matches = guard.as_ref().is_some_and(|w| {
            w.workspace == req.workspace
                && w.model == req.model
                && (req.native_session_id.is_none() || req.native_session_id == w.conversation_id)
        });

        if !matches {
            if let Some(mut old) = guard.take() {
                let _ = old.child.kill().await;
            }
            let mut cmd = Command::new(&self.bin);
            cmd.current_dir(&req.workspace);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            cmd.args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--mode",
                if req.safe_mode { "accept-edits" } else { "auto" },
            ]);
            if !req.safe_mode {
                cmd.arg("--dangerously-skip-permissions");
            }
            if let Some(model) = &req.model {
                cmd.args(["--model", model]);
            }
            if let Some(conv) = &req.native_session_id {
                cmd.args(["--conversation", conv]);
            }
            let Ok(mut child) = cmd.spawn() else {
                return None;
            };
            let stdin = child.stdin.take()?;
            let stdout = BufReader::new(child.stdout.take()?).lines();
            *guard = Some(WarmAgyProcess {
                model: req.model.clone(),
                workspace: req.workspace.clone(),
                conversation_id: req.native_session_id.clone(),
                child,
                stdin,
                stdout,
            });
        }

        let warm = guard.as_mut()?;
        let msg = json!({
            "type": "user",
            "message": { "role": "user", "content": prompt_with_attachments }
        });
        let line = format!("{msg}\n");
        if warm.stdin.write_all(line.as_bytes()).await.is_err()
            || warm.stdin.flush().await.is_err()
        {
            if let Some(mut old) = guard.take() {
                let _ = old.child.kill().await;
            }
            return None;
        }

        let mut emitted_any = false;
        loop {
            tokio::select! {
                line_res = warm.stdout.next_line() => {
                    match line_res {
                        Ok(Some(l)) => {
                            if let Ok(v) = serde_json::from_str::<Value>(l.trim()) {
                                if let Some(sid) = extract_first_str(&v, &["conversation_id"]) {
                                    warm.conversation_id = Some(sid.to_string());
                                }
                            }
                            if Self::handle_agy_json_line(&l, tx, &mut emitted_any) {
                                let _ = tx.send(StreamEvent::Done);
                                return Some(Ok(()));
                            }
                        }
                        _ => {
                            if let Some(mut old) = guard.take() {
                                let _ = old.child.kill().await;
                            }
                            if emitted_any {
                                let _ = tx.send(StreamEvent::Done);
                                return Some(Ok(()));
                            }
                            return None;
                        }
                    }
                }
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        if let Some(mut old) = guard.take() {
                            let _ = old.child.kill().await;
                        }
                        let _ = tx.send(StreamEvent::Error("Cancelled by user.".to_string()));
                        let _ = tx.send(StreamEvent::Done);
                        return Some(Ok(()));
                    }
                }
            }
        }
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
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut prompt_with_attachments = req.prompt.clone();
        if !req.attachments.is_empty() {
            prompt_with_attachments.push_str("\n\n[ATTACHED MEDIA/FILES]");
            for att in &req.attachments {
                prompt_with_attachments.push_str(&format!(
                    "\n- [{}] {}",
                    att.kind.label(),
                    att.path
                ));
            }
        }

        if let Some(res) = self
            .try_warm_turn(&req, &prompt_with_attachments, &tx, &mut cancel_rx)
            .await
        {
            return res;
        }

        let mut cmd = Command::new(&self.bin);
        cmd.current_dir(&req.workspace);
        cmd.stdin(Stdio::null());
        cmd.args([
            "--output-format",
            "stream-json",
            "--mode",
            if req.safe_mode { "accept-edits" } else { "auto" },
        ]);
        if !req.safe_mode {
            cmd.arg("--dangerously-skip-permissions");
        }

        if let Some(model) = &req.model {
            cmd.args(["--model", model]);
        }
        if let Some(conv) = &req.native_session_id {
            cmd.args(["--conversation", conv]);
        }

        let mut added_dirs = std::collections::HashSet::new();
        for att in &req.attachments {
            if let Some(parent) = std::path::Path::new(&att.path).parent() {
                let p_str = parent.to_string_lossy().to_string();
                if added_dirs.insert(p_str.clone()) {
                    cmd.args(["--add-dir", &p_str]);
                }
            }
        }

        cmd.arg(format!("-p={prompt_with_attachments}"));

        let mut emitted_any = false;
        stream_process(cmd, tx, cancel_rx, move |line, tx| {
            Self::handle_agy_json_line(line, tx, &mut emitted_any);
        })
        .await
    }
}
