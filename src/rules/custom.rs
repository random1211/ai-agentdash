use std::fs;
use std::path::Path;

use regex::Regex;
use serde_json::Value;

use super::{changes, Flag, Severity};

// flag titles are &'static str, so user titles go in the detail
pub fn check(root: &Path, tool: &str, event: &Value) -> Vec<Flag> {
    let Ok(file) = fs::read_to_string(root.join(".agentdashrules")) else {
        return Vec::new();
    };
    let command = event["tool_input"]["command"].as_str().unwrap_or("");
    let edits = changes(tool, event);

    file.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            // only split twice, the regex itself may contain |
            let mut parts = line.splitn(3, '|').map(str::trim);
            let (level, title, pattern) = (parts.next()?, parts.next()?, parts.next()?);
            let regex = Regex::new(pattern).ok()?;
            let hit = regex.is_match(command) || edits.iter().any(|(_, new)| regex.is_match(new));

            let severity = match level {
                "critical" => Severity::Critical,
                "high" => Severity::High,
                "low" => Severity::Low,
                _ => Severity::Medium,
            };
            hit.then(|| Flag::new(severity, "Custom rule", title))
        })
        .collect()
}
