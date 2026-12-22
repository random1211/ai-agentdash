mod auth;
mod code;
mod custom;
mod deps;
mod files;
mod ignore;
mod protect;
mod secrets;
mod shell;
mod tests;

use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::{score, store};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

pub struct Flag {
    pub severity: Severity,
    pub title: &'static str,
    pub detail: String,
}

impl Flag {
    fn new(severity: Severity, title: &'static str, detail: impl Into<String>) -> Self {
        Self { severity, title, detail: detail.into() }
    }
}

pub fn check(record: &Value) -> Vec<Flag> {
    let event = &record["event"];

    // a `verify` run is ours, not something the agent did
    if record["independent"] == true {
        return Vec::new();
    }

    // PreToolUse also fires for calls that get denied, so only judge what ran
    let ran = matches!(
        event["hook_event_name"].as_str(),
        Some("PostToolUse" | "PostToolUseFailure")
    );
    if !ran {
        return Vec::new();
    }

    let root = Path::new(record["root"].as_str().unwrap_or("."));
    let tool = event["tool_name"].as_str().unwrap_or("");

    let mut flags = shell::check(tool, event);
    flags.extend(secrets::check(tool, event));
    flags.extend(files::check(tool, event, root));
    flags.extend(deps::check(tool, event));
    flags.extend(tests::check(tool, event));
    flags.extend(auth::check(tool, event));
    flags.extend(code::check(tool, event));
    flags.extend(custom::check(root, tool, event));
    flags.extend(protect::check(root, tool, event));
    ignore::apply(root, &mut flags);
    // added after the ignore list, so it can't hide its own tampering
    flags.extend(ignore::tampering(tool, event));
    flags
}

/// Before and after text for every change a tool call made to a file.
pub fn changes<'a>(tool: &str, event: &'a Value) -> Vec<(&'a str, &'a str)> {
    let input = &event["tool_input"];
    let pair = |edit: &'a Value| {
        (
            edit["old_string"].as_str().unwrap_or(""),
            edit["new_string"].as_str().unwrap_or(""),
        )
    };

    match tool {
        "Write" => vec![(
            event["tool_response"]["originalFile"].as_str().unwrap_or(""),
            input["content"].as_str().unwrap_or(""),
        )],
        "Edit" => vec![pair(input)],
        "MultiEdit" => input["edits"].as_array().into_iter().flatten().map(pair).collect(),
        _ => Vec::new(),
    }
}

pub fn print_latest(project: &Path) -> Result<()> {
    let flags: Vec<Flag> = store::latest(project)?.iter().flat_map(check).collect();

    for flag in &flags {
        let level = format!("{:?}", flag.severity).to_uppercase();
        println!("{level:<9} {}: {}", flag.title, flag.detail);
    }
    let score = score::score(&flags);
    println!("{} flagged, grade {} ({score}/100)", flags.len(), score::grade(score));

    Ok(())
}
