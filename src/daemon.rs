use crate::providers::{ProviderRegistry, TurnRequest};
use crate::types::{Attachment, ModelInfo, ProviderKind, StreamEvent, UsageStats};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DaemonRequest {
    Ping,
    ListModels {
        provider: ProviderKind,
    },
    RunTurn {
        provider: ProviderKind,
        model: Option<String>,
        prompt: String,
        native_session_id: Option<String>,
        attachments: Vec<Attachment>,
        safe_mode: bool,
        use_warm: bool,
        #[serde(default)]
        web_search: bool,
    },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong { workspace: String },
    Models { models: Vec<ModelInfo> },
    TextDelta { text: String },
    ToolNote { note: String },
    NativeSessionId { id: String },
    Usage(UsageStats),
    RateLimited { reason: String },
    Error { message: String },
    Done,
}

impl From<StreamEvent> for DaemonResponse {
    fn from(ev: StreamEvent) -> Self {
        match ev {
            StreamEvent::TextDelta(text) => Self::TextDelta { text },
            StreamEvent::ToolNote(note) => Self::ToolNote { note },
            StreamEvent::NativeSessionId(id) => Self::NativeSessionId { id },
            StreamEvent::Usage(u) => Self::Usage(u),
            StreamEvent::RateLimited(reason) => Self::RateLimited { reason },
            StreamEvent::Error(message) => Self::Error { message },
            StreamEvent::Done => Self::Done,
        }
    }
}

impl DaemonResponse {
    pub fn into_stream_event(self) -> Option<StreamEvent> {
        match self {
            Self::TextDelta { text } => Some(StreamEvent::TextDelta(text)),
            Self::ToolNote { note } => Some(StreamEvent::ToolNote(note)),
            Self::NativeSessionId { id } => Some(StreamEvent::NativeSessionId(id)),
            Self::Usage(u) => Some(StreamEvent::Usage(u)),
            Self::RateLimited { reason } => Some(StreamEvent::RateLimited(reason)),
            Self::Error { message } => Some(StreamEvent::Error(message)),
            Self::Done => Some(StreamEvent::Done),
            _ => None,
        }
    }
}

pub async fn run_daemon_server(bind_addr: &str, workspace: PathBuf) -> Result<()> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind Conduit daemon on {bind_addr}"))?;
    let registry = Arc::new(ProviderRegistry::new());
    println!(
        "Conduit daemon listening on {} (workspace: {})",
        bind_addr,
        workspace.display()
    );
    println!("Connect from another machine with: conduit attach {bind_addr}");

    loop {
        let (socket, peer) = listener.accept().await?;
        let reg = registry.clone();
        let ws = workspace.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(socket, reg, ws).await {
                eprintln!("[{peer}] client closed: {e}");
            }
        });
    }
}

async fn handle_client(
    socket: TcpStream,
    registry: Arc<ProviderRegistry>,
    workspace: PathBuf,
) -> Result<()> {
    let (read_half, write_half) = socket.into_split();
    let writer = Arc::new(Mutex::new(write_half));
    let mut lines = BufReader::new(read_half).lines();
    let active_cancel: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: DaemonRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                send_resp(
                    &writer,
                    &DaemonResponse::Error {
                        message: format!("invalid request: {e}"),
                    },
                )
                .await?;
                continue;
            }
        };

        match req {
            DaemonRequest::Ping => {
                send_resp(
                    &writer,
                    &DaemonResponse::Pong {
                        workspace: workspace.to_string_lossy().to_string(),
                    },
                )
                .await?;
            }
            DaemonRequest::ListModels { provider } => {
                let models = registry.get(provider).list_models().await.unwrap_or_default();
                send_resp(&writer, &DaemonResponse::Models { models }).await?;
            }
            DaemonRequest::Cancel => {
                if let Some(tx) = active_cancel.lock().await.as_ref() {
                    let _ = tx.send(true);
                }
            }
            DaemonRequest::RunTurn {
                provider,
                model,
                prompt,
                native_session_id,
                attachments,
                safe_mode,
                use_warm,
                web_search,
            } => {
                let (tx, mut rx) = mpsc::unbounded_channel();
                let (cancel_tx, cancel_rx) = watch::channel(false);
                *active_cancel.lock().await = Some(cancel_tx);

                let adapter = registry.get(provider);
                let turn_req = TurnRequest {
                    prompt,
                    model,
                    workspace: workspace.clone(),
                    native_session_id,
                    attachments,
                    safe_mode,
                    use_warm,
                    web_search,
                };
                tokio::spawn(async move {
                    if let Err(e) = adapter.run_turn(turn_req, tx.clone(), cancel_rx).await {
                        let _ = tx.send(StreamEvent::Error(e.to_string()));
                        let _ = tx.send(StreamEvent::Done);
                    }
                });

                let w_clone = writer.clone();
                let cancel_slot = active_cancel.clone();
                tokio::spawn(async move {
                    while let Some(ev) = rx.recv().await {
                        let is_done = matches!(ev, StreamEvent::Done);
                        let resp: DaemonResponse = ev.into();
                        let _ = send_resp(&w_clone, &resp).await;
                        if is_done {
                            break;
                        }
                    }
                    *cancel_slot.lock().await = None;
                });
            }
        }
    }

    Ok(())
}

async fn send_resp(
    writer: &Arc<Mutex<tokio::net::tcp::OwnedWriteHalf>>,
    resp: &DaemonResponse,
) -> Result<()> {
    let mut line = serde_json::to_string(resp)?;
    line.push('\n');
    let mut w = writer.lock().await;
    w.write_all(line.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

pub async fn run_remote_turn(
    addr: String,
    req: DaemonRequest,
    tx: mpsc::UnboundedSender<StreamEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    let stream = TcpStream::connect(&addr)
        .await
        .with_context(|| format!("failed to connect to Conduit daemon at {addr}"))?;
    let (read_half, mut write_half) = stream.into_split();

    let mut req_line = serde_json::to_string(&req)?;
    req_line.push('\n');
    write_half.write_all(req_line.as_bytes()).await?;
    write_half.flush().await?;

    let mut lines = BufReader::new(read_half).lines();
    loop {
        tokio::select! {
            line_res = lines.next_line() => {
                match line_res? {
                    Some(l) => {
                        if let Ok(resp) = serde_json::from_str::<DaemonResponse>(l.trim()) {
                            let is_done = matches!(resp, DaemonResponse::Done);
                            if let Some(ev) = resp.into_stream_event() {
                                let _ = tx.send(ev);
                            }
                            if is_done {
                                break;
                            }
                        }
                    }
                    None => {
                        let _ = tx.send(StreamEvent::Done);
                        break;
                    }
                }
            }
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    let mut cancel_line = serde_json::to_string(&DaemonRequest::Cancel)?;
                    cancel_line.push('\n');
                    let _ = write_half.write_all(cancel_line.as_bytes()).await;
                    let _ = write_half.flush().await;
                }
            }
        }
    }
    Ok(())
}
