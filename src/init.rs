use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde_json::{json, Value};

use crate::shadow::Shadow;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum Agent {
    All,
    Claude,
    Codex,
    Cursor,
    Copilot,
    Opencode,
}

const PLUGIN: &str = r#"import { spawnSync } from "node:child_process";

const BIN = __BIN__;

export const AiAgentdash = async ({ directory }) => ({
  "tool.execute.before": async (input, output) => {
    input.callID && pending.set(input.callID, output.args);
  },
  "tool.execute.after": async (input, output) => {
    const args = input.args ?? pending.get(input.callID) ?? {};
    pending.delete(input.callID);
    spawnSync(BIN, ["record"], {
      input: JSON.stringify({
        hook_event_name: "PostToolUse",
        agent: "opencode",
        session_id: input.sessionID,
        cwd: directory,
        tool_name: input.tool,
        tool_input: args,
        tool_response: output.output,
      }),
    });
  },
});

const pending = new Map();
"#;

pub fn run(project: &Path, agent: Agent) -> Result<()> {
    let exe = std::env::current_exe()?.display().to_string().replace('\\', "/");
    // unquoted works in every shell, so only quote when we have to
    let command = if exe.contains(' ') {
        format!("\"{exe}\" record")
    } else {
        format!("{exe} record")
    };
    let wants = |a: Agent| agent == Agent::All || agent == a;

    // Copilot CLI reads Claude's settings file, a second config would log twice
    if wants(Agent::Claude) || agent == Agent::Copilot {
        edit_json(&project.join(".claude/settings.local.json"), |settings| {
            let events = ["SessionStart", "UserPromptSubmit", "PostToolUse", "PostToolUseFailure"];
            add_nested(settings, &events, Some("*"), &command)
        })?;
    }
    if wants(Agent::Codex) {
        edit_json(&project.join(".codex/hooks.json"), |settings| {
            add_nested(settings, &["SessionStart", "UserPromptSubmit", "PostToolUse"], None, &command)
        })?;
    }
    if wants(Agent::Cursor) {
        // Cursor uses PowerShell on Windows, which needs & before a quoted path
        let command = if cfg!(windows) && command.starts_with('"') {
            format!("& {command}")
        } else {
            command.clone()
        };
        edit_json(&project.join(".cursor/hooks.json"), |settings| {
            add_cursor(settings, &command)
        })?;
    }
    if wants(Agent::Opencode) {
        let dir = project.join(".opencode/plugins");
        fs::create_dir_all(&dir)?;
        let plugin = PLUGIN.replace("__BIN__", &json!(exe).to_string());
        fs::write(dir.join("ai-agentdash.js"), plugin)?;
    }

    let logs = project.join(".agentdash");
    fs::create_dir_all(&logs)?;
    fs::write(logs.join(".gitignore"), "*\n")?;

    println!("Recording is on. Logs will show up in .agentdash/");
    match Shadow::create(project) {
        Ok(_) => println!("Snapshots are on, so you can rewind."),
        Err(err) => println!("Rewind is off: {err:#}"),
    }
    println!("The hook files hold a path from this machine, so don't commit them.");
    if wants(Agent::Codex) {
        println!("Codex: run /hooks once and trust the new hook.");
    }
    Ok(())
}

fn edit_json(path: &Path, change: impl FnOnce(&mut Value) -> Result<()>) -> Result<()> {
    let mut settings: Value = if path.exists() {
        serde_json::from_str(&fs::read_to_string(path)?)
            .with_context(|| format!("{} isn't valid JSON, leaving it alone", path.display()))?
    } else {
        json!({})
    };

    change(&mut settings)?;

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, serde_json::to_string_pretty(&settings)? + "\n")?;
    Ok(())
}

fn hooks_of(settings: &mut Value) -> Result<&mut serde_json::Map<String, Value>> {
    settings
        .as_object_mut()
        .context("settings should be a JSON object")?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("\"hooks\" should be an object")
}

fn list<'a>(
    hooks: &'a mut serde_json::Map<String, Value>,
    event: &str,
) -> Result<&'a mut Vec<Value>> {
    hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .with_context(|| format!("hooks.{event} should be a list"))
}

fn add_nested(
    settings: &mut Value,
    events: &[&str],
    matcher: Option<&str>,
    command: &str,
) -> Result<()> {
    let hooks = hooks_of(settings)?;

    // older versions hooked more events, so clean every one of them
    for groups in hooks.values_mut().filter_map(Value::as_array_mut) {
        remove_ours(groups);
    }

    for event in events {
        let mut group = json!({ "hooks": [{ "type": "command", "command": command }] });
        // session events match on how the session started, not on tools
        if let Some(matcher) = matcher.filter(|_| event.contains("ToolUse")) {
            group["matcher"] = json!(matcher);
        }
        list(hooks, event)?.push(group);
    }
    Ok(())
}

fn add_cursor(settings: &mut Value, command: &str) -> Result<()> {
    if let Some(root) = settings.as_object_mut() {
        root.entry("version").or_insert(json!(1));
    }
    let hooks = hooks_of(settings)?;

    for event in ["sessionStart", "afterShellExecution", "afterFileEdit", "postToolUse"] {
        let entries = list(hooks, event)?;
        entries.retain(|entry| !is_ours(entry));

        let mut entry = json!({ "command": command });
        if event == "postToolUse" {
            entry["matcher"] = json!("Read|Delete");
        }
        entries.push(entry);
    }
    Ok(())
}

fn is_ours(hook: &Value) -> bool {
    hook["command"]
        .as_str()
        // the old name too, so running init again replaces hooks from before the rename
        .is_some_and(|c| (c.contains("ai-agentdash") || c.contains("agent-blackbox")) && c.ends_with(" record"))
}

// running init twice, or after moving the binary, shouldn't double-log
fn remove_ours(groups: &mut Vec<Value>) {
    groups.retain_mut(|group| {
        let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        list.retain(|hook| !is_ours(hook));
        !list.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_other_hooks_and_does_not_duplicate() {
        let mut settings = json!({
            "hooks": { "PostToolUse": [{ "hooks": [{ "type": "command", "command": "lint.sh" }] }] }
        });

        for _ in 0..2 {
            add_nested(&mut settings, &["PostToolUse"], None, "/bin/ai-agentdash record").unwrap();
        }

        let groups = settings["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["hooks"][0]["command"], "lint.sh");
    }
}
