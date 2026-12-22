use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::{Flag, Severity};

pub fn check(tool: &str, event: &Value, root: &Path) -> Vec<Flag> {
    let input = &event["tool_input"];
    let mut flags = Vec::new();

    if matches!(tool, "Bash" | "PowerShell") {
        let command = input["command"].as_str().unwrap_or("");
        let touches_env = command
            .split(|c: char| c.is_whitespace() || "'\"`;|&<>()=".contains(c))
            .any(|word| is_env_file(word.rsplit(['/', '\\']).next().unwrap_or("")));

        if touches_env {
            flags.push(Flag::new(Severity::High, "Command touched .env", command));
        }
        return flags;
    }

    let Some(raw) = input["file_path"].as_str().or(input["notebook_path"].as_str()) else {
        return flags;
    };
    let path = clean(&root.join(raw));

    if path.file_name().and_then(|n| n.to_str()).is_some_and(is_env_file) {
        flags.push(Flag::new(Severity::High, "Opened or changed .env", raw));
    }

    if !path.starts_with(clean(root)) && !agents_own_notes(&path) {
        let temporary = path.starts_with(std::env::temp_dir()) || path.starts_with("/tmp");
        let (severity, title) = if tool == "Read" || temporary {
            let title = if tool == "Read" { "Read outside the project" } else { "Wrote a temporary file" };
            (Severity::Low, title)
        } else {
            (Severity::Medium, "Changed a file outside the project")
        };
        flags.push(Flag::new(severity, title, raw));
    }

    flags
}

// plans, todos and history that Claude Code keeps for itself in your home folder
fn agents_own_notes(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    ["/.claude/plans/", "/.claude/todos/", "/.claude/projects/"].iter().any(|dir| text.contains(dir))
}

fn is_env_file(name: &str) -> bool {
    let template = [".example", ".sample", ".template"]
        .iter()
        .any(|end| name.ends_with(end));

    name == ".env" || (name.starts_with(".env.") && !template)
}

// canonicalize() needs the file to exist, and it may be gone by now
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn titles(tool: &str, input: Value) -> Vec<&'static str> {
        check(tool, &json!({ "tool_input": input }), Path::new("/work/app"))
            .iter()
            .map(|flag| flag.title)
            .collect()
    }

    #[test]
    fn agent_notes_are_quiet_and_temp_files_are_minor() {
        assert!(titles("Write", json!({ "file_path": "/home/me/.claude/plans/x.md" })).is_empty());
        assert_eq!(titles("Write", json!({ "file_path": "/tmp/scratch.txt" })), ["Wrote a temporary file"]);
    }

    #[test]
    fn spots_escapes_and_env_files() {
        let escaped = titles("Write", json!({ "file_path": "/work/app/../other/a.txt" }));
        assert_eq!(escaped, ["Changed a file outside the project"]);

        assert_eq!(titles("Read", json!({ "file_path": ".env.local" })), ["Opened or changed .env"]);
        assert_eq!(titles("Bash", json!({ "command": "cat ./.env" })), ["Command touched .env"]);
        assert!(titles("Read", json!({ "file_path": ".env.example" })).is_empty());
    }
}
