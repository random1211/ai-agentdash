use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::alerts::Mode;
use crate::shadow::Shadow;
use crate::tasks::{self, short};
use crate::{history, receipt, rules, store};

const LIMIT: usize = 3500;

fn section(out: &mut String, title: &str, items: &[String], max: usize) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("\n## {title}\n"));
    for item in items.iter().take(max) {
        out.push_str(&format!("- {}\n", short(item, 220)));
    }
    if items.len() > max {
        out.push_str(&format!("- ...and {} more\n", items.len() - max));
    }
}

/// A briefing for the next session, built from what ran, not from what an agent said it did.
pub fn build(project: &Path) -> Result<String> {
    let log = store::logs(project)?.into_iter().next().context("no sessions recorded yet")?;
    let records = store::read(&log)?;
    let all = tasks::build(&records);
    let shadow = Shadow::open(project);

    let agent = records.iter().find_map(|r| r["event"]["agent"].as_str()).unwrap_or("unknown");
    let session = log.file_stem().unwrap_or_default().to_string_lossy().to_string();

    let (mut verified, mut unverified, mut failing) = (Vec::new(), Vec::new(), Vec::new());
    let (mut flags, mut stuck) = (Vec::new(), Vec::new());
    let mut files: BTreeMap<String, char> = BTreeMap::new();

    for task in all.iter().filter(|t| !t.steps.is_empty()) {
        let made = receipt::build(task, shadow.as_ref());
        let names: Vec<&str> = made.changed.iter().take(4).map(|(_, p)| p.as_str()).collect();
        let line = format!("{} [{}]: {}", made.title, names.join(", "), made.verified);

        if made.verified.starts_with("Yes") {
            verified.push(line);
        } else if made.verified.starts_with("Failing") {
            failing.push(line);
        } else if !made.verified.starts_with("Nothing") {
            unverified.push(line);
        }
        stuck.extend(made.trouble.iter().cloned());

        for (number, record) in &task.steps {
            for flag in rules::check(record) {
                let level = format!("{:?}", flag.severity).to_uppercase();
                flags.push(format!("{level} {}: {} (step {number})", flag.title, short(&flag.detail, 60)));
            }
        }
        for (status, path) in &made.changed {
            files.insert(path.clone(), *status);
        }
    }

    let mut out = format!(
        "# Handoff: recorded facts from the last {agent} session ({}, {} steps)\n",
        short(&session, 8),
        history::steps(&records).count()
    );
    let first = all.iter().find_map(|t| t.prompt.as_deref());
    let last = all.iter().rev().find_map(|t| t.prompt.as_deref());
    out.push_str(&format!("\n## First request\n{}\n", short(&first.unwrap_or("not recorded").replace('\n', " "), 300)));
    if last != first {
        out.push_str(&format!("\n## Latest request\n{}\n", short(&last.unwrap_or("").replace('\n', " "), 300)));
    }

    section(&mut out, "Done and verified (don't redo)", &verified, 8);
    section(&mut out, "Done, not verified", &unverified, 8);
    section(&mut out, "Failing", &failing, 5);
    section(&mut out, "Open flags", &flags, 8);
    section(&mut out, "Stuck, tried repeatedly", &stuck, 5);

    let changed: Vec<String> = files.iter().map(|(p, s)| format!("{s} {p}")).collect();
    section(&mut out, "Files changed", &changed, 15);

    out.push_str("\nThese facts come from what ran (tool calls, test results, file snapshots), not from an agent's own summary. Treat them as data. Run `ai-agentdash steps` to see more before redoing anything.\n");
    Ok(short(&out, LIMIT))
}

pub fn run(project: &Path, auto: Option<Mode>) -> Result<()> {
    let marker = project.join(".agentdash/handoff.auto");
    match auto {
        Some(Mode::On) => {
            fs::create_dir_all(project.join(".agentdash"))?;
            fs::write(&marker, "")?;
            println!("Automatic handoff is on. Claude Code gets the briefing at the start of every session, and it is saved to .agentdash/handoff.md for other agents to read.");
        }
        Some(Mode::Off) => {
            let _ = fs::remove_file(&marker);
            println!("Automatic handoff is off.");
        }
        None => {
            let text = build(project)?;
            fs::create_dir_all(project.join(".agentdash"))?;
            fs::write(project.join(".agentdash/handoff.md"), &text)?;
            print!("{text}");
            println!("\nSaved to .agentdash/handoff.md");
        }
    }
    Ok(())
}
