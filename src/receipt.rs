use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value};

use crate::rules::{self, Flag};
use crate::config;
use crate::verify;
use crate::team;
use crate::shadow::Shadow;
use crate::store;
use crate::tasks::{self, short, Task};

static VERIFY: LazyLock<Regex> = LazyLock::new(|| {
    // at the start of a command, so `pip install pytest-cov` doesn't count as a test run
    Regex::new(r"(?m)(?:^|[;&|(`])\s*(?:(?:sudo|time|env|nohup)\s+)*(?:(?:uv|poetry|pipenv)\s+run\s+|python3?\s+-m\s+)?(?:(?:npm|pnpm|yarn|bun)\s+(?:run\s+)?(?:test|build|lint|typecheck|check)|npx\s+(?:vitest|jest|tsc|eslint)|pytest|vitest|jest|tsc|cargo\s+(?:test|build|check|clippy)|go\s+(?:test|build|vet)|make\s+(?:test|check|build)|phpunit|dotnet\s+(?:test|build)|mvn\s+(?:test|verify)|(?:\./)?gradlew?\s+(?:test|build)|rspec)\b")
        .unwrap()
});

// agents that don't report exit codes still print how the run ended
static BROKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[1-9]\d* (?:failed|failing)\b|\bFAIL\b|test result: FAILED|npm ERR!|error\[E\d+\]|Traceback \(most recent|panicked at|exit code [1-9]")
        .unwrap()
});

pub const DOCS: [&str; 5] = [".md", ".txt", ".png", ".jpg", ".svg"];
pub const SENSITIVE: [&str; 13] = [
    ".github/", "package.json", "package-lock", "cargo.toml", "cargo.lock", "dockerfile",
    "docker-compose", ".env", "migration", "tsconfig", "vite.config", "webpack", "config",
];

pub struct Receipt {
    pub title: String,
    pub asked: Option<String>,
    pub changed: Vec<(char, String)>,
    pub stat: String,
    pub verified: String,
    pub scope: Vec<String>,
    pub trouble: Vec<String>,
    pub flags: Vec<Flag>,
}

pub fn build(task: &Task, shadow: Option<&Shadow>) -> Receipt {
    // stop at the agent's last step, what a later `verify` run writes isn't part of the task
    let last = task
        .steps
        .iter()
        .rev()
        .find(|(_, r)| r["independent"] != true)
        .and_then(|(_, r)| r["after"].as_str());
    let (changed, stat) = match (shadow, task.base, last) {
        (Some(shadow), Some(base), Some(last)) => {
            (shadow.changed(base, last).unwrap_or_default(), shadow.stat(base, last))
        }
        _ => (from_tools(&task.steps), String::new()),
    };

    Receipt {
        title: task.title(),
        asked: task.prompt.clone(),
        scope: scope(task.prompt.as_deref(), &changed),
        changed,
        stat,
        verified: verified(&task.steps),
        trouble: trouble(&task.steps),
        flags: task.steps.iter().flat_map(|(_, r)| rules::check(r)).collect(),
    }
}

pub fn tool(record: &Value) -> &str {
    record["event"]["tool_name"].as_str().unwrap_or("")
}

pub fn command(record: &Value) -> &str {
    record["event"]["tool_input"]["command"].as_str().unwrap_or("")
}

pub fn path_of(record: &Value) -> &str {
    let input = &record["event"]["tool_input"];
    input["file_path"].as_str().or(input["notebook_path"].as_str()).unwrap_or("")
}

pub fn is_shell(record: &Value) -> bool {
    matches!(tool(record), "Bash" | "PowerShell")
}

fn collect_text(value: &Value, out: &mut String) {
    match value {
        Value::String(text) => {
            out.push_str(text);
            out.push('\n');
        }
        Value::Array(items) => items.iter().for_each(|item| collect_text(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect_text(item, out)),
        _ => {}
    }
}

pub fn is_verify(record: &Value) -> bool {
    if record["independent"] == true {
        return true;
    }
    if !is_shell(record) {
        return false;
    }
    let text = command(record);
    if VERIFY.is_match(text) {
        return true;
    }
    // the project's own test command, from `verify | ...` in the rules file
    let root = Path::new(record["root"].as_str().unwrap_or("."));
    config::load(root).verify.is_some_and(|custom| text.contains(custom.as_str()))
}

pub fn failed(record: &Value) -> bool {
    let event = &record["event"];
    if event["hook_event_name"] == "PostToolUseFailure" {
        return true;
    }
    // our own run has a real exit code, so the output text isn't second-guessed
    if record["independent"] == true {
        return false;
    }
    // the raw strings, not the JSON, where a line break is two characters and hides word edges
    let mut output = String::new();
    collect_text(&event["tool_response"], &mut output);
    // summaries come last
    BROKEN.is_match(&verify::tail(&output, 20_000))
}

pub fn edited(record: &Value) -> bool {
    match tool(record) {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            !DOCS.iter().any(|ext| path_of(record).ends_with(ext))
        }
        _ => is_shell(record) && !is_verify(record) && !record["after"].is_null() && record["before"] != record["after"],
    }
}

fn from_tools(steps: &[(usize, &Value)]) -> Vec<(char, String)> {
    let files: BTreeSet<String> = steps
        .iter()
        .flat_map(|(_, r)| {
            let root = Path::new(r["root"].as_str().unwrap_or("."));
            team::event_paths(root, &r["event"])
        })
        .collect();
    files.into_iter().map(|path| ('M', path)).collect()
}

pub fn verified(steps: &[(usize, &Value)]) -> String {
    let mut edit = None;
    let mut check = None;

    for (number, record) in steps {
        if is_verify(record) {
            check = Some((*number, failed(record), short(command(record), 60)));
        } else if edited(record) {
            edit = Some(*number);
        }
    }

    match (edit, check) {
        (None, _) => "Nothing to verify, no code changes".into(),
        (Some(_), None) => "No: no tests or build were run".into(),
        (Some(edit), Some((step, bad, cmd))) if step > edit => {
            if bad {
                format!("Failing: `{cmd}` failed at step {step}")
            } else {
                format!("Yes: `{cmd}` passed after the last edit (step {step})")
            }
        }
        (Some(edit), Some((step, _, _))) => {
            format!("Stale: edited at step {edit}, after the last test run (step {step})")
        }
    }
}

fn scope(prompt: Option<&str>, files: &[(char, String)]) -> Vec<String> {
    let ask = prompt.map(str::to_lowercase);
    let mentioned = |path: &str| {
        ask.as_ref().is_some_and(|ask| {
            path.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .any(|part| part.len() >= 4 && ask.contains(part))
        })
    };
    let top = |path: &str| path.split('/').next().unwrap_or("").to_string();

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, path) in files {
        *counts.entry(top(path)).or_default() += 1;
    }
    let main = counts.iter().max_by_key(|(_, n)| **n).map(|(dir, _)| dir.clone());

    let mut notes = Vec::new();
    for (_, path) in files {
        let lower = path.to_lowercase();
        if DOCS.iter().any(|ext| lower.ends_with(ext)) || mentioned(path) {
            continue;
        }
        if SENSITIVE.iter().any(|name| lower.contains(name)) {
            let why = if ask.is_some() { "config or build file, not in the request" } else { "config or build file changed" };
            notes.push(format!("{path}: {why}"));
        } else if ask.is_some() && files.len() >= 3 && Some(top(path)) != main {
            notes.push(format!("{path}: away from the rest of the change"));
        }
    }
    notes
}

fn trouble(steps: &[(usize, &Value)]) -> Vec<String> {
    let mut fails: BTreeMap<&str, usize> = BTreeMap::new();
    let mut edits: BTreeMap<&str, usize> = BTreeMap::new();

    for (_, record) in steps.iter().filter(|(_, r)| r["independent"] != true) {
        if is_shell(record) && record["event"]["hook_event_name"] == "PostToolUseFailure" {
            *fails.entry(command(record)).or_default() += 1;
        }
        if matches!(tool(record), "Write" | "Edit" | "MultiEdit") && !path_of(record).is_empty() {
            *edits.entry(path_of(record)).or_default() += 1;
        }
    }

    let mut notes = Vec::new();
    for (cmd, n) in fails.into_iter().filter(|(_, n)| *n >= 3) {
        notes.push(format!("`{}` failed {n} times", short(cmd, 50)));
    }
    for (path, n) in edits.into_iter().filter(|(_, n)| *n >= 5) {
        notes.push(format!("{path} was edited {n} times"));
    }
    notes
}

fn count_files(r: &Receipt) -> String {
    let plural = if r.changed.len() == 1 { "file" } else { "files" };
    let stat = if r.stat.is_empty() { String::new() } else { format!(", {}", r.stat) };
    format!("{} {plural}{stat}", r.changed.len())
}

fn kind(status: char) -> &'static str {
    match status {
        'A' => "added",
        'D' => "deleted",
        _ => "changed",
    }
}

pub fn text(number: usize, r: &Receipt) -> String {
    let mut out = format!("Task {number}: {}\n", r.title);
    let mut row = |label: &str, value: String| out.push_str(&format!("{label:<10}{value}\n"));

    row("Changed", count_files(r));
    for (status, path) in &r.changed {
        row("", format!("{status} {path}"));
    }
    row("Verified", r.verified.clone());
    for (i, note) in r.scope.iter().enumerate() {
        row(if i == 0 { "Review" } else { "" }, note.clone());
    }
    for (i, note) in r.trouble.iter().enumerate() {
        row(if i == 0 { "Trouble" } else { "" }, note.clone());
    }
    row("Flags", r.flags.len().to_string());
    out
}

/// Ready to paste into a pull request.
pub fn markdown(r: &Receipt) -> String {
    let mut out = format!("## {}\n\n", r.title);
    if let Some(ask) = &r.asked {
        out.push_str(&format!("**Request:** {}\n\n", short(&ask.replace('\n', " "), 300)));
    }
    out.push_str(&format!("**Changed:** {}\n", count_files(r)));
    for (status, path) in &r.changed {
        out.push_str(&format!("- `{path}` ({})\n", kind(*status)));
    }
    out.push_str(&format!("\n**Verification:** {}\n", r.verified));

    let notes: Vec<String> = r
        .scope
        .iter()
        .chain(&r.trouble)
        .cloned()
        .chain(r.flags.iter().map(|f| format!("{}: {}", f.title, short(&f.detail, 80))))
        .collect();
    if !notes.is_empty() {
        out.push_str("\n**Review notes:**\n");
        for note in notes {
            out.push_str(&format!("- {note}\n"));
        }
    }
    out.push_str("\n_Summarised from the agent's log by ai-agentdash._\n");
    out
}

pub fn json(r: &Receipt, number: usize) -> Value {
    json!({
        "number": number,
        "title": r.title,
        "asked": r.asked,
        "changed": r.changed,
        "stat": r.stat,
        "verified": r.verified,
        "scope": r.scope,
        "trouble": r.trouble,
        "flags": r.flags.iter().map(|f| json!({
            "level": format!("{:?}", f.severity).to_lowercase(),
            "title": f.title,
            "detail": f.detail,
        })).collect::<Vec<_>>(),
        "pr": markdown(r),
    })
}

pub fn print(project: &Path, task: Option<usize>, pr: bool) -> Result<()> {
    let records = store::latest(project)?;
    let all = tasks::build(&records);
    let shadow = Shadow::open(project);

    let task = match task {
        Some(n) => all.get(n.wrapping_sub(1)),
        None => all.iter().rev().find(|t| !t.steps.is_empty()),
    }
    .context("no such task, the latest session has no tool calls yet")?;

    let receipt = build(task, shadow.as_ref());
    print!("{}", if pr { markdown(&receipt) } else { text(task.number, &receipt) });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(tool: &str, input: Value, event: &str) -> Value {
        json!({ "event": { "hook_event_name": event, "tool_name": tool, "tool_input": input } })
    }

    #[test]
    fn reads_failures_out_of_structured_output() {
        let run = |stdout: &str| {
            json!({ "event": { "hook_event_name": "PostToolUse", "tool_response": { "stdout": stdout, "stderr": "" } } })
        };

        assert!(failed(&run("running\n3 failed, 1 passed")));
        assert!(failed(&run("ok\nFAIL src/a.test.ts")));
        assert!(!failed(&run("12 passed\n0 failed")));
    }

    #[test]
    fn verification_depends_on_order() {
        let edit = step("Edit", json!({ "file_path": "src/a.ts" }), "PostToolUse");
        let test = step("Bash", json!({ "command": "npm test" }), "PostToolUse");
        let broken = step("Bash", json!({ "command": "npm test" }), "PostToolUseFailure");

        assert!(verified(&[(1, &edit), (2, &test)]).starts_with("Yes"));
        assert!(verified(&[(1, &test), (2, &edit)]).starts_with("Stale"));
        assert!(verified(&[(1, &edit), (2, &broken)]).starts_with("Failing"));
        assert!(verified(&[(1, &edit)]).starts_with("No"));
    }

    #[test]
    fn scope_notes_unrequested_config() {
        let files = [('M', "src/checkout.ts".to_string()), ('M', "package.json".to_string())];
        let notes = scope(Some("fix the checkout total"), &files);

        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("package.json"));
    }
}
