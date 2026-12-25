use crate::types::ProviderKind;
use chrono::{DateTime, Utc};
use std::path::PathBuf;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct ProviderQuota {
    pub provider: ProviderKind,
    pub headline: String,
    pub details: Vec<String>,
    pub remaining_pct: Option<u8>,
    pub healthy: bool,
    pub updated_at: DateTime<Utc>,
}

fn resolve_agy_bin() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join("agy").join("bin").join("agy.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("agy"))
}

fn resolve_opencode_bin() -> PathBuf {
    dirs::config_dir()
        .map(|d| {
            d.join("npm")
                .join("node_modules")
                .join("@opencode")
                .join("cli")
                .join("bin")
                .join("opencode.exe")
        })
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("opencode"))
}

async fn fetch_agy_quota() -> ProviderQuota {
    let out = Command::new(resolve_agy_bin()).arg("usage").output().await;
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let mut details = Vec::new();
            let mut min_pct: Option<u8> = None;
            for line in text.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() >= 3 {
                    let pct = parts[2].trim().trim_end_matches('%').parse::<u8>().ok();
                    if let Some(p) = pct {
                        min_pct = Some(min_pct.map_or(p, |cur| cur.min(p)));
                    }
                    details.push(format!("{} — {} ({})", parts[0], parts[1], parts[2]));
                } else if !line.trim().is_empty() {
                    details.push(line.trim().to_string());
                }
            }
            let headline = match min_pct {
                Some(p) => format!("{p}% min remaining"),
                None => "Available".to_string(),
            };
            ProviderQuota {
                provider: ProviderKind::Antigravity,
                headline,
                details,
                remaining_pct: min_pct,
                healthy: min_pct.map_or(true, |p| p > 0),
                updated_at: Utc::now(),
            }
        }
        Ok(o) => ProviderQuota {
            provider: ProviderKind::Antigravity,
            headline: "Usage check failed".to_string(),
            details: vec![String::from_utf8_lossy(&o.stderr).trim().to_string()],
            remaining_pct: None,
            healthy: true,
            updated_at: Utc::now(),
        },
        Err(e) => ProviderQuota {
            provider: ProviderKind::Antigravity,
            headline: "Unavailable".to_string(),
            details: vec![e.to_string()],
            remaining_pct: None,
            healthy: false,
            updated_at: Utc::now(),
        },
    }
}

async fn fetch_codex_quota() -> ProviderQuota {
    let auth_exists = dirs::home_dir()
        .map(|h| h.join(".codex").join("auth.json").exists())
        .unwrap_or(false);
    let cache_exists = dirs::home_dir()
        .map(|h| h.join(".codex").join("models_cache.json").exists())
        .unwrap_or(false);
    ProviderQuota {
        provider: ProviderKind::Codex,
        headline: if auth_exists {
            "Authenticated".to_string()
        } else {
            "Not signed in".to_string()
        },
        details: vec![
            format!("auth.json: {}", if auth_exists { "present" } else { "missing" }),
            format!(
                "models_cache.json: {}",
                if cache_exists { "cached" } else { "missing" }
            ),
            "Codex CLI reports rate limits inline during turns.".to_string(),
        ],
        remaining_pct: None,
        healthy: auth_exists,
        updated_at: Utc::now(),
    }
}

async fn fetch_opencode_quota() -> ProviderQuota {
    let out = Command::new(resolve_opencode_bin())
        .arg("stats")
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let summary_lines: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|l| {
                    l.contains("sessions")
                        || l.contains("prompts")
                        || l.contains("tool success")
                })
                .map(str::to_string)
                .collect();
            let headline = summary_lines
                .get(1)
                .or_else(|| summary_lines.first())
                .cloned()
                .unwrap_or_else(|| "Ready".to_string());
            ProviderQuota {
                provider: ProviderKind::OpenCode,
                headline,
                details: if summary_lines.is_empty() {
                    vec!["OpenCode ready.".to_string()]
                } else {
                    summary_lines
                },
                remaining_pct: None,
                healthy: true,
                updated_at: Utc::now(),
            }
        }
        _ => ProviderQuota {
            provider: ProviderKind::OpenCode,
            headline: "Ready (stats unavailable)".to_string(),
            details: vec!["Run `opencode stats` for details.".to_string()],
            remaining_pct: None,
            healthy: true,
            updated_at: Utc::now(),
        },
    }
}

pub async fn fetch_all_quotas() -> Vec<ProviderQuota> {
    let (agy, codex, oc) = tokio::join!(
        fetch_agy_quota(),
        fetch_codex_quota(),
        fetch_opencode_quota()
    );
    vec![agy, codex, oc]
}
