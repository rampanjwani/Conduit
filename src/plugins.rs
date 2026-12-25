use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub source: &'static str,
    pub skill_count: usize,
    pub mcp_count: usize,
}

fn count_skills(plugin_dir: &Path) -> usize {
    let skills_dir = plugin_dir.join("skills");
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir() && e.path().join("SKILL.md").exists())
        .count()
}

fn count_mcp(plugin_dir: &Path) -> usize {
    let mcp_path = plugin_dir.join("mcp.json");
    let Ok(raw) = fs::read_to_string(mcp_path) else {
        return 0;
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("servers").and_then(|s| s.as_array()).map(|a| a.len()))
        .unwrap_or(0)
}

fn scan_plugins_root(root: &Path, source: &'static str, out: &mut Vec<PluginInfo>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let folder_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if folder_name.is_empty() || folder_name.starts_with('.') {
            continue;
        }
        let manifest_path = dir.join("plugin.json");
        let manifest = if let Ok(raw) = fs::read_to_string(&manifest_path) {
            serde_json::from_str::<PluginManifest>(&raw).unwrap_or(PluginManifest {
                name: folder_name,
                version: default_version(),
                description: String::new(),
                enabled: true,
            })
        } else {
            PluginManifest {
                name: folder_name,
                version: default_version(),
                description: "Conduit plugin bundle".to_string(),
                enabled: true,
            }
        };

        let skill_count = count_skills(&dir);
        let mcp_count = count_mcp(&dir);
        out.push(PluginInfo {
            manifest,
            dir,
            source,
            skill_count,
            mcp_count,
        });
    }
}

pub fn discover_plugins(workspace: &Path) -> Vec<PluginInfo> {
    let mut list = Vec::new();
    scan_plugins_root(&workspace.join(".conduit").join("plugins"), "project", &mut list);
    if let Some(home) = dirs::home_dir() {
        scan_plugins_root(&home.join(".conduit").join("plugins"), "global", &mut list);
    }
    list.sort_by(|a, b| {
        a.manifest
            .name
            .to_lowercase()
            .cmp(&b.manifest.name.to_lowercase())
    });
    list
}

pub fn set_plugin_enabled(plugin: &mut PluginInfo, enabled: bool) -> anyhow::Result<()> {
    plugin.manifest.enabled = enabled;
    let manifest_path = plugin.dir.join("plugin.json");
    fs::write(manifest_path, serde_json::to_string_pretty(&plugin.manifest)?)?;
    Ok(())
}

pub fn scaffold_plugin(name: &str, description: &str) -> anyhow::Result<PathBuf> {
    let dir = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".conduit")
        .join("plugins")
        .join(name);
    fs::create_dir_all(dir.join("skills"))?;
    let manifest = PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: description.to_string(),
        enabled: true,
    };
    fs::write(
        dir.join("plugin.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_roundtrip_defaults_enabled() {
        let json = r#"{"name":"my-plugin","description":"Test plugin"}"#;
        let m: PluginManifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.name, "my-plugin");
        assert!(m.enabled);
        assert_eq!(m.version, "0.1.0");
    }
}
