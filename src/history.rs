use std::io::{self, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::shadow::Shadow;
use crate::{actions, store, tasks};

/// Tool calls in the order the report numbers them.
pub fn steps(records: &[Value]) -> impl Iterator<Item = &Value> {
    records.iter().filter(|r| {
        matches!(
            r["event"]["hook_event_name"].as_str(),
            Some("PostToolUse" | "PostToolUseFailure")
        )
    })
}

pub fn list(project: &Path) -> Result<()> {
    // the step list is still useful without git, only the file names under it need snapshots
    let shadow = Shadow::open(project);
    let records = store::latest(project)?;

    for task in tasks::build(&records).iter().filter(|t| !t.steps.is_empty()) {
        println!("Task {}: {}", task.number, task.title());

        for (number, record) in &task.steps {
            let event = &record["event"];
            let input = &event["tool_input"];
            let what = input["command"].as_str().or(input["file_path"].as_str()).unwrap_or("");
            let tool = event["tool_name"].as_str().unwrap_or("?");
            println!("{number:>3}  {tool}  {}", what.lines().next().unwrap_or(""));

            if let (Some(shadow), Some((before, after))) = (&shadow, snapshots(record)) {
                for (status, path) in shadow.changed(before, after)? {
                    println!("       {status} {path}");
                }
            }
        }
    }
    Ok(())
}

pub fn diff(project: &Path, step: usize) -> Result<()> {
    let shadow = open(project)?;
    let records = store::latest(project)?;
    let (before, after) = at(&records, step)?;

    print!("{}", shadow.diff(before, after)?);
    Ok(())
}

pub fn undo(project: &Path, step: usize, file: &str, yes: bool) -> Result<()> {
    let shadow = open(project)?;
    let records = store::latest(project)?;
    let (before, _) = at(&records, step)?;

    let file = file.replace('\\', "/");
    let file = file.trim_start_matches("./");
    let now = shadow.snapshot()?;
    if !shadow.has(before, file) && !shadow.has(&now, file) {
        bail!("{file} isn't tracked, check the path with `ai-agentdash steps`");
    }

    println!("{file} goes back to how it was before step {step}. Later changes to it are dropped.");
    if confirm(yes)? {
        announce(&now);
        shadow.restore(before, file)?;
        actions::log(project, "undo", &agent_at(&records, step), 1);
        finish(&shadow)?;
    }
    Ok(())
}

pub fn rewind(project: &Path, step: Option<usize>, task: Option<usize>, to: Option<String>, yes: bool) -> Result<()> {
    let shadow = open(project)?;
    let mut agent = "unknown".to_string();
    let target = match (step, task, to) {
        // only a snapshot id, so nothing here can be read by git as an option
        (_, _, Some(commit)) if !commit.is_empty() && commit.chars().all(|c| c.is_ascii_hexdigit()) => commit,
        (_, _, Some(_)) => bail!("that isn't a snapshot id, copy the one printed by the last rewind"),
        (_, Some(n), None) => {
            let records = store::latest(project)?;
            let all = tasks::build(&records);
            let found = all.get(n.wrapping_sub(1));
            if let Some((_, first)) = found.and_then(|t| t.steps.first()) {
                agent = agent_of(first);
            }
            found
                .and_then(|t| t.base)
                .map(str::to_string)
                .with_context(|| format!("task {n} has no snapshot to go back to"))?
        }
        (Some(step), None, None) => {
            let records = store::latest(project)?;
            agent = agent_at(&records, step);
            at(&records, step)?.0.to_string()
        }
        _ => bail!("say which step or task, like `ai-agentdash rewind 3` or `rewind --task 2`"),
    };

    // saved first, so the rewind itself can be undone
    let now = shadow.snapshot()?;
    let changed = shadow.changed(&target, &now)?;
    if changed.is_empty() {
        println!("Nothing to change.");
        return Ok(());
    }

    for (status, path) in &changed {
        let action = match status {
            'A' => "delete ",
            'D' => "recreate",
            _ => "restore",
        };
        println!("{action}  {path}");
    }

    if confirm(yes)? {
        announce(&now);
        // deletions first, so a new folder can't be in the way of an old file
        let (added, others): (Vec<_>, Vec<_>) = changed.iter().partition(|(status, _)| *status == 'A');
        for (_, path) in added.into_iter().chain(others) {
            shadow.restore(&target, path)?;
        }
        // going back to a saved snapshot isn't a verdict on any agent
        if agent != "unknown" {
            actions::log(project, "rewind", &agent, changed.len());
        }
        finish(&shadow)?;
    }
    Ok(())
}

fn agent_of(record: &Value) -> String {
    record["event"]["agent"].as_str().unwrap_or("unknown").to_string()
}

fn agent_at(records: &[Value], step: usize) -> String {
    step.checked_sub(1)
        .and_then(|i| steps(records).nth(i))
        .map_or_else(|| "unknown".to_string(), agent_of)
}

// printed before anything changes, so it is there even if a restore fails halfway
fn announce(previous: &str) {
    println!("Current state saved. To undo this: ai-agentdash rewind --to {previous}");
}

fn finish(shadow: &Shadow) -> Result<()> {
    shadow.snapshot()?;
    println!("Done.");
    Ok(())
}

fn open(project: &Path) -> Result<Shadow> {
    Shadow::open(project).context("no snapshots here, run `ai-agentdash init` (needs git)")
}

fn snapshots(record: &Value) -> Option<(&str, &str)> {
    Some((record["before"].as_str()?, record["after"].as_str()?))
}

pub fn at(records: &[Value], step: usize) -> Result<(&str, &str)> {
    let record = step
        .checked_sub(1)
        .and_then(|i| steps(records).nth(i))
        .with_context(|| format!("there is no step {step}"))?;
    snapshots(record).with_context(|| format!("step {step} has no snapshot"))
}

pub fn confirm(yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    print!("Continue? [y/N] ");
    io::stdout().flush()?;

    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}
