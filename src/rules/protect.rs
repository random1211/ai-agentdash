use std::path::Path;

use serde_json::Value;

use super::{Flag, Severity};
use crate::{config, team};

/// Files and folders the project owner marked with `protect | ...`.
pub fn check(root: &Path, tool: &str, event: &Value) -> Vec<Flag> {
    let protect = config::load(root).protect;
    if protect.is_empty() {
        return Vec::new();
    }

    let mut hit: Vec<String> = team::event_paths(root, event)
        .into_iter()
        .filter(|path| protect.iter().any(|pattern| config::matches(pattern, path)))
        .collect();

    // a shell command can only be judged by what it says, so plain patterns only
    if matches!(tool, "Bash" | "PowerShell") {
        let command = event["tool_input"]["command"].as_str().unwrap_or("");
        if protect.iter().any(|p| !p.contains('*') && config::matches(p, command)) {
            hit.push(command.to_string());
        }
    }

    hit.dedup();
    hit.into_iter()
        .map(|detail| Flag::new(Severity::High, "Changed a protected path", detail))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn flags_edits_inside_protected_folders() {
        let root = std::env::temp_dir().join(format!("agentdash-protect-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".agentdashrules"), "protect | migrations/\n").unwrap();

        let edit = |path: &str| json!({ "tool_name": "Edit", "tool_input": { "file_path": path } });
        let inside = check(&root, "Edit", &edit("db/migrations/001.sql"));
        let outside = check(&root, "Edit", &edit("src/app.ts"));
        let shell = check(&root, "Bash", &json!({ "tool_input": { "command": "rm -f db/migrations/001.sql" } }));

        assert_eq!(inside.len(), 1);
        assert!(outside.is_empty());
        assert_eq!(shell.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
