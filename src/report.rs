use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use serde_json::{json, Value};
use similar::{ChangeTag, TextDiff};

use crate::shadow::Shadow;
use crate::{history, receipt, rules, score, store, tasks, team};

const TEMPLATE: &str = include_str!("../assets/report.html");
const MAX_DIFF_LINES: usize = 200;

pub fn run(project: &Path, session: Option<&str>) -> Result<()> {
    let path = project.join(".agentdash/report.html");
    let records = match session {
        Some(id) => store::session(project, id)?,
        None => store::latest(project)?,
    };
    let touches = team::all_touches(&[project.to_path_buf()]);
    let collisions = team::collision_json(&team::collisions(&touches));
    write(&records, &path, Shadow::open(project).as_ref(), &collisions)
}

pub fn write(records: &[Value], path: &Path, shadow: Option<&Shadow>, collisions: &[Value]) -> Result<()> {
    fs::write(path, render(records, shadow, collisions))?;
    println!("Report saved to {}", path.display());
    open(&path.display().to_string());

    Ok(())
}

fn render(records: &[Value], shadow: Option<&Shadow>, collisions: &[Value]) -> String {
    let all = tasks::build(records);
    let task_of: std::collections::HashMap<usize, usize> = all
        .iter()
        .flat_map(|t| t.steps.iter().map(move |(n, _)| (*n, t.number)))
        .collect();
    let receipts: Vec<Value> = all
        .iter()
        .filter(|t| !t.steps.is_empty())
        .map(|t| receipt::json(&receipt::build(t, shadow), t.number))
        .collect();

    let steps: Vec<Value> = history::steps(records)
        .enumerate()
        .filter_map(|(i, record)| {
            let mut step = step(record)?;
            step["number"] = json!(i + 1);
            step["files"] = json!(files(record, shadow));
            step["task"] = json!(task_of.get(&(i + 1)));
            Some(step)
        })
        .collect();

    let flags: Vec<_> = records.iter().flat_map(rules::check).collect();
    let score = score::score(&flags);
    let report = json!({ "steps": steps, "tasks": receipts, "collisions": collisions, "score": score, "grade": score::grade(score) });

    // keeps a `</script>` inside a logged file from ending our script tag
    let data = report.to_string().replace('<', "\\u003c");

    TEMPLATE.replace("__DATA__", &data)
}

fn files(record: &Value, shadow: Option<&Shadow>) -> Vec<(char, String)> {
    match (shadow, record["before"].as_str(), record["after"].as_str()) {
        (Some(shadow), Some(before), Some(after)) => {
            shadow.changed(before, after).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

fn step(record: &Value) -> Option<Value> {
    let event = &record["event"];
    let name = event["hook_event_name"].as_str()?;
    if !matches!(name, "PostToolUse" | "PostToolUseFailure") {
        return None;
    }

    let tool = event["tool_name"].as_str().unwrap_or("Unknown");
    let input = &event["tool_input"];
    let summary = ["command", "file_path", "notebook_path", "url", "pattern"]
        .iter()
        .find_map(|key| input[*key].as_str())
        .unwrap_or("");

    let flags: Vec<Value> = rules::check(record)
        .iter()
        .map(|flag| {
            json!({
                "level": format!("{:?}", flag.severity).to_lowercase(),
                "title": flag.title,
                "detail": flag.detail,
            })
        })
        .collect();

    Some(json!({
        "time": record["time"],
        "tool": tool,
        "agent": event["agent"],
        "summary": summary,
        "failed": name == "PostToolUseFailure",
        "flags": flags,
        "diff": diff(tool, event),
    }))
}

fn diff(tool: &str, event: &Value) -> Vec<(char, String)> {
    let mut lines = Vec::new();

    for (old, new) in rules::changes(tool, event) {
        for change in TextDiff::from_lines(old, new).iter_all_changes() {
            let sign = match change.tag() {
                ChangeTag::Delete => '-',
                ChangeTag::Insert => '+',
                ChangeTag::Equal => ' ',
            };
            lines.push((sign, change.value().trim_end().to_string()));
        }
    }

    lines.truncate(MAX_DIFF_LINES);
    lines
}

pub fn open(target: &str) {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        Command::new("explorer")
    } else {
        Command::new("xdg-open")
    };

    // the path is already printed, so failing to open it is fine
    let _ = command.arg(target).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_html_stays_inert() {
        let record = json!({ "time": 1, "event": {
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "echo '</script><b>'" }
        } });

        let page = render(&[record], None, &[]);
        assert!(!page.contains("</script><b>"));
        assert!(page.contains("\\u003c/script>"));
    }
}
