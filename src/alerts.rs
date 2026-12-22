use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::Result;
use clap::ValueEnum;
use serde_json::Value;

use crate::rules::{self, Severity};
use crate::tasks::short;
use crate::team;

#[derive(Clone, Copy, ValueEnum)]
pub enum Mode {
    On,
    Off,
}

pub fn set(project: &Path, mode: Mode) -> Result<()> {
    let marker = project.join(".agentdash/alerts");
    match mode {
        Mode::On => {
            fs::create_dir_all(project.join(".agentdash"))?;
            fs::write(marker, "")?;
            println!("Alerts are on, for critical flags and stuck loops. macOS and Linux only for now.");
        }
        Mode::Off => {
            let _ = fs::remove_file(marker);
            println!("Alerts are off.");
        }
    }
    Ok(())
}

/// Never blocks and never fails the hook, a missed alert is fine.
pub fn check(root: &Path, record: &Value, log: &Path) {
    if !root.join(".agentdash/alerts").exists() {
        return;
    }

    for flag in rules::check(record).iter().filter(|f| f.severity == Severity::Critical) {
        notify(flag.title, &flag.detail);
    }

    if let Some(path) = team::recent_collision(root, record, log) {
        notify("Two agents, one file", &format!("both edited {path} within 5 minutes"));
    }

    let event = &record["event"];
    if event["hook_event_name"] == "PostToolUseFailure" {
        let command = event["tool_input"]["command"].as_str().unwrap_or("");
        let log = fs::read_to_string(log).unwrap_or_default();
        let repeats = log
            .lines()
            .rev()
            .take(40)
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|r| {
                r["event"]["hook_event_name"] == "PostToolUseFailure"
                    && r["event"]["tool_input"]["command"].as_str() == Some(command)
            })
            .count();

        // exactly four, so it speaks up once and not on every retry after
        if !command.is_empty() && repeats == 4 {
            notify("Agent looks stuck", &format!("same command failed 4 times: {command}"));
        }
    }
}

fn notify(title: &str, detail: &str) {
    let clean: String = detail
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .filter(|c| !"\"'\\`$".contains(*c))
        .collect();
    let body = short(&clean, 90);

    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("osascript");
        let script = format!("display notification \"{body}\" with title \"ai-agentdash: {title}\"");
        c.args(["-e", script.as_str()]);
        c
    } else if cfg!(target_os = "linux") {
        let mut c = Command::new("notify-send");
        let heading = format!("ai-agentdash: {title}");
        c.args([heading.as_str(), body.as_str()]);
        c
    } else {
        return;
    };

    let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}
