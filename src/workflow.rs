use crate::types::{ChatMessage, MessageRole, ProviderKind, Session};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetProfile {
    pub name: String,
    pub description: String,
    pub provider: ProviderKind,
    pub model: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub safe_mode: bool,
    #[serde(default)]
    pub auto_failover: bool,
}

pub fn builtin_and_user_presets() -> Vec<PresetProfile> {
    let mut list = vec![
        PresetProfile {
            name: "fast".to_string(),
            description: "Quick, low-latency answers on OpenCode flash model".to_string(),
            provider: ProviderKind::OpenCode,
            model: Some("opencode/deepseek-v4.1-flash-free".to_string()),
            skills: Vec::new(),
            safe_mode: false,
            auto_failover: true,
        },
        PresetProfile {
            name: "deep".to_string(),
            description: "High-reasoning coding on Codex with auto-failover".to_string(),
            provider: ProviderKind::Codex,
            model: Some("gpt-6-luna".to_string()),
            skills: Vec::new(),
            safe_mode: false,
            auto_failover: true,
        },
        PresetProfile {
            name: "agy".to_string(),
            description: "Antigravity balanced Gemini 4 Hydrogen".to_string(),
            provider: ProviderKind::Antigravity,
            model: Some("gemini-4-hydrogen-medium".to_string()),
            skills: Vec::new(),
            safe_mode: false,
            auto_failover: true,
        },
        PresetProfile {
            name: "review".to_string(),
            description: "Safe-mode review (approval gate ON)".to_string(),
            provider: ProviderKind::Antigravity,
            model: Some("gemini-4-hydrogen-high".to_string()),
            skills: Vec::new(),
            safe_mode: true,
            auto_failover: false,
        },
    ];

    if let Some(path) = dirs::home_dir().map(|h| h.join(".conduit").join("presets.json")) {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(user_presets) = serde_json::from_str::<Vec<PresetProfile>>(&raw) {
                for p in user_presets {
                    list.retain(|x| !x.name.eq_ignore_ascii_case(&p.name));
                    list.push(p);
                }
            }
        }
    }
    list
}

/// #8 Smart Auto-Routing: chooses provider/model based on prompt intent.
pub fn auto_route_prompt(prompt: &str, available: &std::collections::HashMap<ProviderKind, bool>) -> (ProviderKind, Option<String>, &'static str) {
    let lower = prompt.to_lowercase();
    let word_count = prompt.split_whitespace().count();
    let is_avail = |p: ProviderKind| *available.get(&p).unwrap_or(&true);

    if (lower.contains("research") || lower.contains("search") || lower.contains("docs") || lower.contains("explain"))
        && is_avail(ProviderKind::Antigravity)
    {
        return (
            ProviderKind::Antigravity,
            Some("gemini-4-hydrogen-medium".to_string()),
            "research/explanation",
        );
    }

    if (lower.contains("implement")
        || lower.contains("refactor")
        || lower.contains("fix")
        || lower.contains("test")
        || lower.contains("bug")
        || word_count > 35)
        && is_avail(ProviderKind::Codex)
    {
        return (ProviderKind::Codex, None, "code/implementation");
    }

    if word_count <= 15 && is_avail(ProviderKind::OpenCode) {
        return (
            ProviderKind::OpenCode,
            Some("opencode/deepseek-v4.1-flash-free".to_string()),
            "quick query",
        );
    }

    (ProviderKind::Antigravity, None, "general")
}

/// #19 Risk classification for Safe Mode approval gate.
pub fn prompt_requires_approval(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    let risky = [
        "rm ",
        "remove ",
        "delete ",
        "drop ",
        "reset --hard",
        "force push",
        "push --force",
        "edit ",
        "write ",
        "refactor",
        "implement",
        "install",
        "run ",
        "execute",
        "migrate",
        "checkout",
    ];
    risky.iter().any(|k| lower.contains(k))
}

/// #15 Extracts the last fenced code block from markdown text.
pub fn extract_last_code_block(markdown: &str) -> Option<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut in_block = false;
    let mut cur = Vec::new();

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_block {
                blocks.push(cur.join("\n"));
                cur.clear();
                in_block = false;
            } else {
                in_block = true;
            }
        } else if in_block {
            cur.push(line);
        }
    }
    if in_block && !cur.is_empty() {
        blocks.push(cur.join("\n"));
    }
    blocks.into_iter().rev().find(|b| !b.trim().is_empty())
}

/// #10 Builds a compact checkpoint summary of older session messages.
pub fn build_compacted_summary(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for msg in messages {
        if !matches!(msg.role, MessageRole::User | MessageRole::Assistant) {
            continue;
        }
        let who = match msg.role {
            MessageRole::User => "User",
            MessageRole::Assistant => "Assistant",
            _ => continue,
        };
        let snippet: String = msg
            .content
            .replace('\n', " ")
            .chars()
            .take(220)
            .collect();
        out.push_str(&format!("- {who}: {snippet}\n"));
        if out.len() > 2_500 {
            out.push_str("...[compacted]");
            break;
        }
    }
    out
}

/// #12 Export session to Markdown file.
pub fn export_session_markdown(session: &Session, out_path: &Path) -> Result<PathBuf> {
    let mut md = String::new();
    md.push_str(&format!("# {}\n\n", session.title));
    md.push_str(&format!("- **Session ID**: `{}`\n", session.id));
    md.push_str(&format!("- **Workspace**: `{}`\n", session.workspace));
    md.push_str(&format!(
        "- **Tokens**: {} in / {} out ({} total)\n\n---\n\n",
        session.usage.input_tokens, session.usage.output_tokens, session.usage.total_tokens
    ));

    for msg in &session.messages {
        let header = match msg.role {
            MessageRole::User => "You".to_string(),
            MessageRole::Assistant => format!(
                "{}{}",
                msg.provider.map(|p| p.display_name()).unwrap_or("Assistant"),
                msg.model
                    .as_deref()
                    .map(|m| format!(" (`{m}`)"))
                    .unwrap_or_default()
            ),
            MessageRole::System => "System".to_string(),
            MessageRole::Tool => "Tool Activity".to_string(),
        };
        md.push_str(&format!("### {header}\n\n{}\n\n", msg.content));
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(out_path, md)?;
    Ok(out_path.to_path_buf())
}

/// #4 Git diff & file revert helpers.
#[derive(Debug, Clone)]
pub struct DiffFileEntry {
    pub status: String,
    pub path: String,
    pub diff_text: String,
}

pub async fn load_git_diff_entries(workspace: &Path) -> Vec<DiffFileEntry> {
    let Ok(status_out) = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(workspace)
        .output()
        .await
    else {
        return Vec::new();
    };
    if !status_out.status.success() {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&status_out.stdout);
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let st = line[..2].trim().to_string();
        let file_path = line[3..].trim().trim_matches('"').to_string();
        let diff_out = Command::new("git")
            .args(["diff", "--", &file_path])
            .current_dir(workspace)
            .output()
            .await
            .ok();
        let diff_text = diff_out
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Status: {st} (untracked or staged; check `git diff --cached`)"));
        entries.push(DiffFileEntry {
            status: st,
            path: file_path,
            diff_text,
        });
    }
    entries
}

pub async fn revert_git_file(workspace: &Path, rel_path: &str) -> Result<String> {
    let out = Command::new("git")
        .args(["checkout", "--", rel_path])
        .current_dir(workspace)
        .output()
        .await?;
    if out.status.success() {
        Ok(format!("Reverted {rel_path}"))
    } else {
        Ok(format!(
            "Revert note: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub async fn create_git_worktree(workspace: &Path, name: &str) -> Result<PathBuf> {
    let target = workspace
        .parent()
        .unwrap_or(workspace)
        .join(format!("conduit-wt-{name}"));
    let out = Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            &format!("conduit/{name}"),
            &target.to_string_lossy(),
        ])
        .current_dir(workspace)
        .output()
        .await?;
    if out.status.success() {
        Ok(target)
    } else {
        anyhow::bail!(
            "{}",
            String::from_utf8_lossy(&out.stderr).trim().to_string()
        )
    }
}

/// #16 Workspace file & git-status sidebar discovery.
#[derive(Debug, Clone)]
pub struct SidebarFile {
    pub rel_path: String,
    pub git_flag: Option<String>,
}

pub fn discover_sidebar_files(workspace: &Path) -> Vec<SidebarFile> {
    let mut git_flags = std::collections::HashMap::new();
    if let Ok(out) = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(workspace)
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if line.len() >= 4 {
                    let st = line[..2].trim().to_string();
                    let p = line[3..].trim().trim_matches('"').to_string();
                    git_flags.insert(p, st);
                }
            }
        }
    }

    let mut files = Vec::new();
    collect_files_shallow(workspace, workspace, 0, 3, &git_flags, &mut files);
    // Show git-modified files first, then alphabetical.
    files.sort_by(|a, b| {
        b.git_flag
            .is_some()
            .cmp(&a.git_flag.is_some())
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    files.truncate(150);
    files
}

fn collect_files_shallow(
    root: &Path,
    cur: &Path,
    depth: usize,
    max_depth: usize,
    git_flags: &std::collections::HashMap<String, String>,
    out: &mut Vec<SidebarFile>,
) {
    if depth > max_depth || out.len() >= 250 {
        return;
    }
    let Ok(entries) = fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if p.is_dir() {
            collect_files_shallow(root, &p, depth + 1, max_depth, git_flags, out);
        } else if p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let git_flag = git_flags.get(&rel).cloned();
            out.push(SidebarFile {
                rel_path: rel,
                git_flag,
            });
        }
    }
}

/// #11 Non-blocking terminal bell + Windows Toast notification.
pub fn send_desktop_notification(title: &str, body: &str) {
    // Terminal bell
    print!("\x07");
    let t = title.replace('\'', " ");
    let b: String = body.replace('\'', " ").chars().take(120).collect();
    #[cfg(windows)]
    {
        let script = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             $t = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
             $n = $t.GetElementsByTagName('text'); $n.Item(0).AppendChild($t.CreateTextNode('{t}')) > $null; \
             $n.Item(1).AppendChild($t.CreateTextNode('{b}')) > $null; \
             $toast = [Windows.UI.Notifications.ToastNotification]::new($t); \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Conduit').Show($toast)"
        );
        tokio::spawn(async move {
            let _ = Command::new("powershell")
                .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
                .output()
                .await;
        });
    }
}

/// #13 Voice-to-Prompt via Windows Speech Recognition (System.Speech).
pub async fn capture_voice_prompt() -> Result<String> {
    #[cfg(windows)]
    {
        let script = r#"
Add-Type -AssemblyName System.Speech
$rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine
$rec.SetInputToDefaultAudioDevice()
$rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
$res = $rec.Recognize([TimeSpan]::FromSeconds(8))
if ($res -ne $null) { Write-Output $res.Text }
"#;
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .await?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.is_empty() {
                anyhow::bail!("No speech detected (8s timeout).");
            } else {
                anyhow::bail!("Mic error: {err}");
            }
        }
        Ok(text)
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("Built-in /mic speech recognition is currently supported on Windows.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_last_fenced_code_block() {
        let md = "Here:\n```rust\nfn a() {}\n```\nAnd better:\n```rust\nfn b() { 42 }\n```\nDone.";
        assert_eq!(extract_last_code_block(md).as_deref(), Some("fn b() { 42 }"));
    }

    #[test]
    fn risk_detector_flags_destructive_or_write_prompts() {
        assert!(prompt_requires_approval("refactor src/main.rs and run tests"));
        assert!(!prompt_requires_approval("what model are you?"));
    }
}
