use std::fs;
use std::path::Path;

use serde_json::Value;

use super::{Flag, Severity};

const PROTECTED: [&str; 7] = [
    ".agentdashignore",
    ".agentdashrules",
    ".agentdash/",
    ".claude/settings",
    ".codex/hooks.json",
    ".cursor/hooks.json",
    ".opencode/plugins/ai-agentdash",
];

pub fn apply(root: &Path, flags: &mut Vec<Flag>) {
    let Ok(list) = fs::read_to_string(root.join(".agentdashignore")) else {
        return;
    };
    let patterns: Vec<&str> = list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();

    flags.retain(|flag| {
        let line = format!("{}: {}", flag.title, flag.detail);
        !patterns.iter().any(|pattern| line.contains(pattern))
    });
}

pub fn tampering(tool: &str, event: &Value) -> Vec<Flag> {
    if tool == "Read" {
        return Vec::new();
    }
    let input = &event["tool_input"];
    let Some(target) = input["file_path"].as_str().or(input["command"].as_str()) else {
        return Vec::new();
    };

    let plain = target.replace('\\', "/");
    if PROTECTED.iter().any(|name| plain.contains(name)) {
        return vec![Flag::new(Severity::High, "Touched the recorder's settings", target)];
    }
    Vec::new()
}
