//! Reads the transcripts Claude Code already keeps, so there's something to see on day one.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::{history, mask, report, rules, score};

pub fn run(project: &Path) -> Result<()> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .context("can't find your home folder")?;
    let folder: String = project
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = Path::new(&home).join(".claude/projects").join(folder);

    let mut worst: Option<(u32, Vec<Value>)> = None;
    for entry in fs::read_dir(&dir).context("no Claude Code history for this folder")? {
        let path = entry?.path();
        if !path.extension().is_some_and(|ext| ext == "jsonl") {
            continue;
        }

        let records = parse(&fs::read_to_string(&path)?, project);
        if records.is_empty() {
            continue;
        }
        let flags: Vec<_> = records.iter().flat_map(rules::check).collect();
        let points = score::score(&flags);
        println!(
            "{}  {:>4} steps  {:>3} flags  grade {}",
            path.file_stem().unwrap_or_default().to_string_lossy(),
            history::steps(&records).count(),
            flags.len(),
            score::grade(points),
        );

        if worst.as_ref().is_none_or(|(low, _)| points < *low) {
            worst = Some((points, records));
        }
    }

    let (_, records) = worst.context("no tool calls found in that history")?;
    println!("Opening the worst one.");
    report::write(&records, &std::env::temp_dir().join("ai-agentdash-scan.html"), None, &[])
}

// tool results come back as user messages too, those aren't prompts
fn prompt_text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty() && !text.starts_with('<')).then(|| text.chars().take(2000).collect())
}

fn parse(transcript: &str, project: &Path) -> Vec<Value> {
    let mut pending: HashMap<String, (Value, Value)> = HashMap::new();
    let mut records = Vec::new();

    for line in transcript.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["type"] == "user" && entry["isMeta"] != true {
            if let Some(prompt) = prompt_text(&entry["message"]["content"]) {
                let mut event = json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt });
                let secrets = mask::scrub(&mut event);
                let root = project.display().to_string();
                records.push(json!({ "time": entry["timestamp"], "root": root, "secrets": secrets, "event": event }));
            }
        }
        let Some(blocks) = entry["message"]["content"].as_array() else {
            continue;
        };

        for block in blocks {
            if block["type"] == "tool_use" {
                if let Some(id) = block["id"].as_str() {
                    pending.insert(id.to_string(), (block.clone(), entry["timestamp"].clone()));
                }
            } else if block["type"] == "tool_result" {
                let id = block["tool_use_id"].as_str().unwrap_or("");
                let Some((call, time)) = pending.remove(id) else {
                    continue;
                };
                let name = if block["is_error"] == true {
                    "PostToolUseFailure"
                } else {
                    "PostToolUse"
                };
                let mut event = json!({
                    "hook_event_name": name,
                    "tool_name": call["name"],
                    "tool_input": call["input"],
                    "tool_response": block["content"],
                });
                let secrets = mask::scrub(&mut event);
                records.push(json!({
                    "time": time,
                    "root": project.display().to_string(),
                    "secrets": secrets,
                    "event": event,
                }));
            }
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_calls_with_results() {
        let transcript = concat!(
            r#"{"message":{"content":[{"type":"tool_use","id":"1","name":"Bash","input":{"command":"git push -f"}}]}}"#,
            "\n",
            r#"{"message":{"content":[{"type":"tool_result","tool_use_id":"1","content":"ok"}]}}"#,
        );
        let records = parse(transcript, Path::new("/p"));

        assert_eq!(records.len(), 1);
        assert_eq!(rules::check(&records[0]).len(), 1);
    }
}
