use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use regex::Regex;
use serde_json::{json, Value};

use crate::shadow::Shadow;
use crate::{adapt, alerts, handoff, mask};

static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[;&|]\s*)(?:(?:bash|sh|zsh|source|python3?|node)\s+(?:-\S+\s+)*|\./)([\w./\-]+\.(?:sh|py|js))\b")
        .unwrap()
});

pub fn run() -> Result<()> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let event: Value = serde_json::from_str(&input)?;

    // only there to snapshot, so your own edits between sessions aren't blamed on step 1
    if matches!(event["hook_event_name"].as_str(), Some("SessionStart" | "sessionStart")) {
        let root = project_root(&event);
        if let Some(shadow) = Shadow::open(&root) {
            let _ = shadow.snapshot();
        }
        // Claude Code adds whatever a SessionStart hook prints to the new session, and this also
        // fires after /compact, which is when the facts are most likely to have been forgotten
        if event.get("cursor_version").is_none() && root.join(".agentdash/handoff.auto").exists() {
            if let Ok(text) = handoff::build(&root) {
                let _ = fs::write(root.join(".agentdash/handoff.md"), &text);
                print!("{text}");
            }
        }
        return Ok(());
    }

    let agent = agent_of(&event).to_string();
    // one hook call is one snapshot, even when a single patch is split into one event per file
    let mut snapshot: Option<Option<(String, String)>> = None;
    for mut event in adapt::normalize(event) {
        event["agent"] = json!(agent);
        let root = project_root(&event);
        // long pasted prompts aren't worth keeping whole
        let prompt: Option<String> = event["prompt"].as_str().map(|p| p.chars().take(2000).collect());
        if let Some(prompt) = prompt {
            event["prompt"] = json!(prompt);
        }
        absolute_path(&root, &mut event);
        let taken = snapshot.get_or_insert_with(|| take_snapshot(&root, &event)).clone();
        attach_script(&mut event);
        let (saved, log) = save(&root, event, taken)?;
        alerts::check(&root, &saved, &log);
    }

    Ok(())
}

fn project_root(event: &Value) -> PathBuf {
    let from_env = ["CLAUDE_PROJECT_DIR", "CURSOR_PROJECT_DIR"]
        .iter()
        .find_map(std::env::var_os)
        .map(PathBuf::from);
    let cwd = PathBuf::from(event["cwd"].as_str().unwrap_or("."));

    from_env
        .or_else(|| event["workspace_roots"][0].as_str().map(PathBuf::from))
        // agents can start in a subfolder, `init` leaves .agentdash at the top
        .or_else(|| cwd.ancestors().find(|d| d.join(".agentdash").is_dir()).map(Path::to_path_buf))
        .unwrap_or(cwd)
}

// payloads don't name the agent, so go by what only that one sends
fn agent_of(event: &Value) -> &str {
    if event.get("cursor_version").is_some() {
        "cursor"
    } else if event.get("turn_id").is_some() {
        "codex"
    } else if event["transcript_path"].as_str().is_some_and(|p| p.contains(".claude")) {
        "claude"
    } else {
        event["agent"].as_str().unwrap_or("unknown")
    }
}

fn take_snapshot(root: &Path, event: &Value) -> Option<(String, String)> {
    let shadow = Shadow::open(root)?;
    let before = shadow.head().ok()?;

    if matches!(event["tool_name"].as_str(), Some("Read" | "Grep" | "Glob")) {
        return Some((before.clone(), before));
    }
    match shadow.snapshot() {
        Ok(after) => Some((before, after)),
        Err(err) => {
            eprintln!("ai-agentdash: no snapshot, {err:#}");
            None
        }
    }
}

// patch paths are relative to where the agent is standing, which may be a subfolder
fn absolute_path(root: &Path, event: &mut Value) {
    let (Some(file), Some(cwd)) = (event["tool_input"]["file_path"].as_str(), event["cwd"].as_str()) else {
        return;
    };
    if Path::new(file).is_relative() && Path::new(cwd) != root {
        let full = Path::new(cwd).join(file).display().to_string();
        event["tool_input"]["file_path"] = json!(full);
    }
}

// read it now, the script may be edited or deleted before the report
fn attach_script(event: &mut Value) {
    let Some(command) = event["tool_input"]["command"].as_str() else {
        return;
    };
    let Some(name) = SCRIPT.captures(command).map(|c| c[1].to_string()) else {
        return;
    };

    let path = Path::new(event["cwd"].as_str().unwrap_or(".")).join(&name);
    let small = fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() < 200_000);
    if let Some(text) = small.then(|| fs::read_to_string(&path).ok()).flatten() {
        event["script"] = json!({ "path": name, "text": text });
    }
}

fn save(root: &Path, mut event: Value, snapshot: Option<(String, String)>) -> Result<(Value, PathBuf)> {
    let session: String = event["session_id"]
        .as_str()
        .unwrap_or("unknown")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();

    let secrets = mask::scrub(&mut event);
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let mut record = json!({
        "time": time,
        "root": root.display().to_string(),
        "secrets": secrets,
        "event": event,
    });
    if let Some((before, after)) = snapshot {
        record["before"] = json!(before);
        record["after"] = json!(after);
    }
    let line = format!("{record}\n");

    let dir = root.join(".agentdash");
    fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        fs::write(ignore, "*\n")?;
    }

    // one write per line, since parallel tool calls can log at the same time
    let log = dir.join(format!("{session}.jsonl"));
    OpenOptions::new().create(true).append(true).open(&log)?.write_all(line.as_bytes())?;

    Ok((record, log))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_patch_paths_against_the_agents_folder() {
        let mut event = json!({ "cwd": "/p/web", "tool_input": { "file_path": "src/a.ts" } });
        absolute_path(Path::new("/p"), &mut event);
        assert!(event["tool_input"]["file_path"].as_str().unwrap().replace('\\', "/").ends_with("/p/web/src/a.ts"));

        let mut at_root = json!({ "cwd": "/p", "tool_input": { "file_path": "src/a.ts" } });
        absolute_path(Path::new("/p"), &mut at_root);
        assert_eq!(at_root["tool_input"]["file_path"], "src/a.ts");
    }

    #[test]
    fn appends_one_line_per_event() {
        let root = std::env::temp_dir().join(format!("agentdash-record-{}", std::process::id()));
        let event = json!({ "session_id": "../abc-1", "tool_name": "Bash" });

        save(&root, event.clone(), None).unwrap();
        save(&root, event, None).unwrap();

        let log = fs::read_to_string(root.join(".agentdash/abc-1.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }
}
