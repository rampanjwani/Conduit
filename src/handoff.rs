use crate::types::{ChatMessage, MessageRole, ProviderKind, Session};
use std::path::Path;
use tokio::process::Command;

const MAX_RECENT_MESSAGES: usize = 6;
const MAX_MSG_CHARS: usize = 1_500;
const MAX_SUMMARY_CHARS: usize = 2_000;

/// Detects whether an error/output string indicates a provider rate limit or quota exhaustion.
pub fn is_rate_limit_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    let patterns = [
        "rate limit",
        "rate_limit",
        "ratelimit",
        "too many requests",
        "429",
        "quota exceeded",
        "quota_exceeded",
        "usage limit",
        "insufficient_quota",
        "credit balance is too low",
        "limit reached",
        "try again later",
        "overloaded_error",
    ];
    patterns.iter().any(|p| lower.contains(p))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}

async fn workspace_git_snapshot(workspace: &Path) -> Option<String> {
    let status = Command::new("git")
        .args(["status", "--short"])
        .current_dir(workspace)
        .output()
        .await
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let status_txt = String::from_utf8_lossy(&status.stdout).trim().to_string();
    let diff = Command::new("git")
        .args(["diff", "--stat"])
        .current_dir(workspace)
        .output()
        .await
        .ok();
    let diff_txt = diff
        .filter(|d| d.status.success())
        .map(|d| String::from_utf8_lossy(&d.stdout).trim().to_string())
        .unwrap_or_default();

    if status_txt.is_empty() && diff_txt.is_empty() {
        return Some("Working tree clean.".to_string());
    }

    let mut combined = String::new();
    if !status_txt.is_empty() {
        combined.push_str("Modified/untracked files:\n");
        combined.push_str(&truncate_chars(&status_txt, 800));
    }
    if !diff_txt.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str("Diff stat:\n");
        combined.push_str(&truncate_chars(&diff_txt, 800));
    }
    Some(combined)
}

fn format_role(msg: &ChatMessage) -> String {
    match msg.role {
        MessageRole::User => "User".to_string(),
        MessageRole::Assistant => match msg.provider {
            Some(p) => format!("Assistant ({})", p.display_name()),
            None => "Assistant".to_string(),
        },
        MessageRole::System => "System".to_string(),
        MessageRole::Tool => "Tool".to_string(),
    }
}

/// Builds a compact cross-provider handoff prompt so a newly selected provider
/// can seamlessly continue the conversation without the user re-prompting.
pub async fn build_handoff_prompt(
    session: &Session,
    pending_prompt: &str,
    target_provider: ProviderKind,
    reason: Option<&str>,
) -> String {
    let uncompacted_start = session.compacted_until.min(session.messages.len());
    let relevant: Vec<&ChatMessage> = session.messages[uncompacted_start..]
        .iter()
        .filter(|m| matches!(m.role, MessageRole::User | MessageRole::Assistant))
        .collect();

    if relevant.is_empty() && session.compacted_summary.is_none() {
        return pending_prompt.to_string();
    }

    let mut out = String::new();
    out.push_str("[CONDUIT CONTEXT HANDOFF]\n");
    if let Some(r) = reason {
        out.push_str(&format!("Switch reason: {r}\n"));
    } else if let Some(prev) = session.last_turn_provider {
        out.push_str(&format!(
            "Continuing session handed off from {} to {}.\n",
            prev.display_name(),
            target_provider.display_name()
        ));
    } else {
        out.push_str(&format!(
            "Resuming synced session on {}.\n",
            target_provider.display_name()
        ));
    }

    // 1. Original goal (first user message across entire session)
    if let Some(first_user) = session
        .messages
        .iter()
        .find(|m| m.role == MessageRole::User)
    {
        out.push_str("\n## Original Goal\n");
        out.push_str(&truncate_chars(&first_user.content, 800));
        out.push('\n');
    }

    if let Some(summary) = &session.compacted_summary {
        out.push_str("\n## Compacted Checkpoint\n");
        out.push_str(&truncate_chars(summary, MAX_SUMMARY_CHARS));
        out.push('\n');
    }

    // 2. Condensed earlier turns if uncompacted history is longer than MAX_RECENT_MESSAGES
    if relevant.len() > MAX_RECENT_MESSAGES {
        let split_idx = relevant.len() - MAX_RECENT_MESSAGES;
        let mut earlier = String::new();
        for msg in &relevant[..split_idx] {
            let one_line = msg.content.replace('\n', " ");
            earlier.push_str(&format!(
                "- {}: {}\n",
                format_role(msg),
                truncate_chars(&one_line, 180)
            ));
        }
        out.push_str("\n## Earlier Turns Summary\n");
        out.push_str(&truncate_chars(&earlier, MAX_SUMMARY_CHARS));
        out.push('\n');
    }

    // 3. Recent turns verbatim
    let recent_start = relevant.len().saturating_sub(MAX_RECENT_MESSAGES);
    out.push_str("\n## Recent Conversation\n");
    for msg in &relevant[recent_start..] {
        out.push_str(&format!(
            "### {}\n{}\n\n",
            format_role(msg),
            truncate_chars(&msg.content, MAX_MSG_CHARS)
        ));
    }

    // 4. Live workspace state
    if let Some(git_info) = workspace_git_snapshot(Path::new(&session.workspace)).await {
        out.push_str("## Workspace State\n");
        out.push_str(&git_info);
        out.push('\n');
    }

    out.push_str("\n[CURRENT USER REQUEST — CONTINUE FROM HERE]\n");
    out.push_str(pending_prompt);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn detects_common_rate_limit_messages() {
        assert!(is_rate_limit_error("HTTP 429 Too Many Requests"));
        assert!(is_rate_limit_error("Error: rate_limit_exceeded for model"));
        assert!(is_rate_limit_error("You have reached your usage limit"));
        assert!(!is_rate_limit_error("Syntax error on line 42"));
    }

    #[tokio::test]
    async fn handoff_includes_original_goal_and_pending_prompt() {
        let mut session = Session::new(
            ".".to_string(),
            ProviderKind::Codex,
            Some("o3".to_string()),
        );
        session.last_turn_provider = Some(ProviderKind::Codex);
        session.messages.push(ChatMessage {
            id: "1".to_string(),
            role: MessageRole::User,
            content: "Build a Rust CLI parser".to_string(),
            provider: None,
            model: None,
            timestamp: Utc::now(),
            attachments: Vec::new(),
        });
        session.messages.push(ChatMessage {
            id: "2".to_string(),
            role: MessageRole::Assistant,
            content: "I created src/cli.rs with clap.".to_string(),
            provider: Some(ProviderKind::Codex),
            model: Some("o3".to_string()),
            timestamp: Utc::now(),
            attachments: Vec::new(),
        });

        let handoff = build_handoff_prompt(
            &session,
            "Now add unit tests for --verbose",
            ProviderKind::OpenCode,
            Some("Codex hit rate limit"),
        )
        .await;

        assert!(handoff.contains("Codex hit rate limit"));
        assert!(handoff.contains("Build a Rust CLI parser"));
        assert!(handoff.contains("I created src/cli.rs with clap."));
        assert!(handoff.contains("Now add unit tests for --verbose"));
    }
}
