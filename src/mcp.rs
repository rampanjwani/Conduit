use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command_or_url: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub is_http: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip, default)]
    pub source: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConduitMcpFile {
    #[serde(default)]
    servers: Vec<McpServerConfig>,
}

pub fn conduit_mcp_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".conduit")
        .join("mcp.json")
}

fn load_conduit_file(path: &Path, source: &str) -> Vec<McpServerConfig> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<ConduitMcpFile>(&raw) else {
        return Vec::new();
    };
    parsed
        .servers
        .into_iter()
        .map(|mut s| {
            s.source = source.to_string();
            s
        })
        .collect()
}

pub fn save_conduit_servers(servers: &[McpServerConfig]) -> anyhow::Result<()> {
    let path = conduit_mcp_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = ConduitMcpFile {
        servers: servers.to_vec(),
    };
    fs::write(path, serde_json::to_string_pretty(&file)?)?;
    Ok(())
}

fn load_agy_mcp_servers(out: &mut HashMap<String, McpServerConfig>) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let path = home.join(".gemini").join("antigravity").join("mcp_config.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(obj) = val.get("mcpServers").and_then(|v| v.as_object()) else {
        return;
    };
    for (name, cfg) in obj {
        let command_or_url = cfg
            .get("command")
            .or_else(|| cfg.get("serverUrl"))
            .or_else(|| cfg.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if command_or_url.is_empty() {
            continue;
        }
        let args = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let is_http = command_or_url.starts_with("http://") || command_or_url.starts_with("https://");
        out.entry(name.to_lowercase()).or_insert(McpServerConfig {
            name: name.clone(),
            command_or_url,
            args,
            env: HashMap::new(),
            is_http,
            enabled: true,
            source: "agy".to_string(),
        });
    }
}

fn load_codex_mcp_servers(out: &mut HashMap<String, McpServerConfig>) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let path = home.join(".codex").join("config.toml");
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let mut current_name: Option<String> = None;
    let mut current_cmd = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Some(name) = current_name.take() {
                if !current_cmd.is_empty() {
                    let is_http = current_cmd.starts_with("http://") || current_cmd.starts_with("https://");
                    out.entry(name.to_lowercase()).or_insert(McpServerConfig {
                        name,
                        command_or_url: std::mem::take(&mut current_cmd),
                        args: Vec::new(),
                        env: HashMap::new(),
                        is_http,
                        enabled: true,
                        source: "codex".to_string(),
                    });
                }
            }
            let section = trimmed.trim_start_matches('[').trim_end_matches(']');
            if let Some(rest) = section.strip_prefix("mcp_servers.") {
                if !rest.contains('.') {
                    current_name = Some(rest.trim_matches('"').to_string());
                    current_cmd.clear();
                }
            }
        } else if current_name.is_some() {
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"');
                if (key == "command" || key == "url") && current_cmd.is_empty() {
                    current_cmd = val.to_string();
                }
            }
        }
    }
    if let Some(name) = current_name {
        if !current_cmd.is_empty() {
            let is_http = current_cmd.starts_with("http://") || current_cmd.starts_with("https://");
            out.entry(name.to_lowercase()).or_insert(McpServerConfig {
                name,
                command_or_url: current_cmd,
                args: Vec::new(),
                env: HashMap::new(),
                is_http,
                enabled: true,
                source: "codex".to_string(),
            });
        }
    }
}

pub fn discover_mcp_servers(workspace: &Path) -> Vec<McpServerConfig> {
    let mut map: HashMap<String, McpServerConfig> = HashMap::new();

    for s in load_conduit_file(&workspace.join(".conduit").join("mcp.json"), "project") {
        map.entry(s.name.to_lowercase()).or_insert(s);
    }
    for s in load_conduit_file(&conduit_mcp_path(), "conduit") {
        map.entry(s.name.to_lowercase()).or_insert(s);
    }
    for plugin in crate::plugins::discover_plugins(workspace) {
        if plugin.manifest.enabled {
            for s in load_conduit_file(&plugin.dir.join("mcp.json"), "plugin") {
                map.entry(s.name.to_lowercase()).or_insert(s);
            }
        }
    }
    load_agy_mcp_servers(&mut map);
    load_codex_mcp_servers(&mut map);

    let mut list: Vec<McpServerConfig> = map.into_values().collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

fn resolve_agy_bin() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("agy").join("bin").join("agy.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("agy"))
}

fn resolve_codex_bin() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| {
            d.join("Microsoft")
                .join("WinGet")
                .join("Packages")
                .join("OpenAI.Codex_Microsoft.Winget.Source_8wekyb3d8bbwe")
                .join("codex-x86_64-pc-windows-msvc.exe")
        })
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("codex"))
}

fn sync_to_opencode_json(servers: &[McpServerConfig]) -> anyhow::Result<()> {
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    let path = home.join(".config").join("opencode").join("opencode.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut root: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let mcp_obj = root
        .as_object_mut()
        .and_then(|o| {
            o.entry("mcp")
                .or_insert_with(|| json!({}))
                .as_object_mut()
        });

    if let Some(mcp_map) = mcp_obj {
        for srv in servers.iter().filter(|s| s.enabled) {
            if srv.is_http {
                mcp_map.insert(
                    srv.name.clone(),
                    json!({
                        "type": "remote",
                        "url": srv.command_or_url,
                        "enabled": true
                    }),
                );
            } else {
                let mut cmd = vec![srv.command_or_url.clone()];
                cmd.extend(srv.args.clone());
                mcp_map.insert(
                    srv.name.clone(),
                    json!({
                        "type": "local",
                        "command": cmd,
                        "enabled": true
                    }),
                );
            }
        }
    }

    fs::write(path, serde_json::to_string_pretty(&root)?)?;
    Ok(())
}

/// Syncs Conduit-managed MCP servers to Antigravity, Codex, and OpenCode.
pub async fn sync_servers_to_providers(servers: Vec<McpServerConfig>) -> String {
    let enabled: Vec<McpServerConfig> = servers.into_iter().filter(|s| s.enabled).collect();
    if enabled.is_empty() {
        return "No enabled Conduit MCP servers to sync.".to_string();
    }

    let agy_bin = resolve_agy_bin();
    let codex_bin = resolve_codex_bin();
    let mut synced = 0usize;

    for srv in &enabled {
        // 1. Antigravity: agy mcp add <name> <commandOrUrl> [args...]
        let mut agy_cmd = Command::new(&agy_bin);
        agy_cmd.args(["mcp", "add"]);
        for (k, v) in &srv.env {
            agy_cmd.args(["--env", &format!("{k}={v}")]);
        }
        if srv.is_http {
            agy_cmd.args(["--type", "http"]);
        }
        agy_cmd.arg(&srv.name);
        agy_cmd.arg(&srv.command_or_url);
        agy_cmd.args(&srv.args);
        let _ = agy_cmd.output().await;

        // 2. Codex: codex mcp add <name> (--url <URL> | -- <COMMAND>...)
        let mut codex_cmd = Command::new(&codex_bin);
        codex_cmd.args(["mcp", "add"]);
        for (k, v) in &srv.env {
            codex_cmd.args(["--env", &format!("{k}={v}")]);
        }
        codex_cmd.arg(&srv.name);
        if srv.is_http {
            codex_cmd.args(["--url", &srv.command_or_url]);
        } else {
            codex_cmd.arg("--");
            codex_cmd.arg(&srv.command_or_url);
            codex_cmd.args(&srv.args);
        }
        let _ = codex_cmd.output().await;

        synced += 1;
    }

    // 3. OpenCode: ~/.config/opencode/opencode.json
    let oc_res = sync_to_opencode_json(&enabled);
    match oc_res {
        Ok(()) => format!("Synced {synced} MCP server(s) to Antigravity, Codex, and OpenCode."),
        Err(e) => format!("Synced {synced} MCP server(s) to agy/codex (opencode note: {e})."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_conduit_mcp_file_roundtrip() {
        let srv = McpServerConfig {
            name: "filesystem".to_string(),
            command_or_url: "npx".to_string(),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-filesystem".to_string()],
            env: HashMap::new(),
            is_http: false,
            enabled: true,
            source: "conduit".to_string(),
        };
        let file = ConduitMcpFile {
            servers: vec![srv],
        };
        let json = serde_json::to_string(&file).unwrap();
        let back: ConduitMcpFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.servers.len(), 1);
        assert_eq!(back.servers[0].name, "filesystem");
    }
}
