use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
    pub body: String,
    pub source: &'static str,
}

pub fn parse_skill_md(raw: &str, folder_name: &str, dir: PathBuf, source: &'static str) -> Skill {
    let normalized = raw.replace("\r\n", "\n");
    let mut name = folder_name.to_string();
    let mut description = String::new();
    let mut body = normalized.trim().to_string();

    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let frontmatter = &rest[..end_idx];
            body = rest[end_idx + 4..].trim().to_string();

            for line in frontmatter.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim().to_lowercase();
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    match key.as_str() {
                        "name" if !val.is_empty() => name = val,
                        "description" => description = val,
                        _ => {}
                    }
                }
            }
        }
    }

    if description.is_empty() {
        description = body
            .lines()
            .find(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
            .unwrap_or("Skill instructions")
            .trim()
            .chars()
            .take(80)
            .collect();
    }

    Skill {
        name,
        description,
        dir,
        body,
        source,
    }
}

fn scan_skills_root(root: &Path, source: &'static str, out: &mut HashMap<String, Skill>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let folder_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if folder_name.is_empty() || folder_name.starts_with('.') {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if let Ok(raw) = fs::read_to_string(&skill_md) {
            let skill = parse_skill_md(&raw, &folder_name, path, source);
            // Keep higher-priority (earlier-scanned) skill if name collides.
            out.entry(skill.name.to_lowercase()).or_insert(skill);
        }
    }
}

pub fn discover_skills(workspace: &Path) -> Vec<Skill> {
    let mut map: HashMap<String, Skill> = HashMap::new();

    // 1. Project-local skills (highest priority)
    scan_skills_root(&workspace.join(".conduit").join("skills"), "project", &mut map);
    scan_skills_root(&workspace.join(".agents").join("skills"), "project", &mut map);

    // 2. Enabled Conduit plugins
    for plugin in crate::plugins::discover_plugins(workspace) {
        if plugin.manifest.enabled {
            scan_skills_root(&plugin.dir.join("skills"), "plugin", &mut map);
        }
    }

    // 3. Global Conduit & installed agent skills
    if let Some(home) = dirs::home_dir() {
        scan_skills_root(&home.join(".conduit").join("skills"), "global", &mut map);
        scan_skills_root(&home.join(".codex").join("skills"), "codex", &mut map);
        scan_skills_root(
            &home.join(".gemini").join("antigravity").join("skills"),
            "agy",
            &mut map,
        );
    }

    let mut skills: Vec<Skill> = map.into_values().collect();
    skills.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    skills
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let raw = "---\nname: rust-review\ndescription: Review Rust code\n---\n# Steps\n1. Check errors.\n";
        let skill = parse_skill_md(raw, "fallback", PathBuf::from("."), "project");
        assert_eq!(skill.name, "rust-review");
        assert_eq!(skill.description, "Review Rust code");
        assert!(skill.body.contains("Check errors."));
    }
}
