//! Who changed what when several agents share a project, or several folders share a repo.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::shadow::Shadow;
use crate::tasks::{self, short};
use crate::{actions, history, receipt, store};

const SAME_FOLDER_MS: u64 = 5 * 60 * 1000;
const OTHER_FOLDER_MS: u64 = 60 * 60 * 1000;
// a shell command that finishes this close to another agent's step can't be pinned on anyone
const BUSY_MS: u64 = 45 * 1000;

#[derive(Clone)]
pub struct Touch {
    pub root: PathBuf,
    pub project: String,
    pub session: String,
    pub agent: String,
    pub step: usize,
    pub time: u64,
    pub path: String,
    /// Snapshot from just before the step.
    pub before: String,
    pub shared: bool,
}

pub struct Collision {
    pub path: String,
    pub first: Touch,
    pub second: Touch,
    pub gap_secs: u64,
    pub same_folder: bool,
}

pub fn roots(project: &Path, also: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = vec![clean(project)];
    for extra in also {
        let full = clean(&project.join(extra));
        if !roots.contains(&full) {
            roots.push(full);
        }
    }
    roots
}

// canonicalize() adds odd prefixes on Windows, which git doesn't like
pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn relative(root: &Path, raw: &str) -> String {
    let full = clean(&root.join(raw));
    let base = clean(root);
    let inside = full.strip_prefix(&base).unwrap_or(full.as_path());
    inside.to_string_lossy().replace('\\', "/")
}

fn name_of(root: &Path) -> String {
    root.file_name().map_or_else(|| "project".to_string(), |n| n.to_string_lossy().to_string())
}

/// Files a tool call named itself, which is exact even when others work at the same time.
fn tool_paths(root: &Path, record: &Value) -> Vec<String> {
    event_paths(root, &record["event"])
}

pub fn event_paths(root: &Path, event: &Value) -> Vec<String> {
    if !matches!(event["tool_name"].as_str(), Some("Write" | "Edit" | "MultiEdit" | "NotebookEdit")) {
        return Vec::new();
    }
    let input = &event["tool_input"];
    match input["file_path"].as_str().or(input["notebook_path"].as_str()) {
        Some(path) => vec![relative(root, path)],
        None => Vec::new(),
    }
}

/// Touches from one session, plus the time of every step it took.
pub fn session_touches(root: &Path, log: &Path, shadow: Option<&Shadow>) -> (Vec<Touch>, Vec<u64>) {
    let records = store::read(log).unwrap_or_default();
    let session = log.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let project = name_of(root);
    let mut touches = Vec::new();
    let mut times = Vec::new();

    for (i, record) in history::steps(&records).enumerate() {
        let event = &record["event"];
        let time = record["time"].as_u64().unwrap_or(0);
        times.push(time);
        // files written by our own test run are not the agent's work
        if record["independent"] == true {
            continue;
        }

        let before = record["before"].as_str();
        let own = tool_paths(root, record);
        let paths: Vec<String> = match (shadow, before, record["after"].as_str()) {
            (_, Some(b), Some(a)) if b == a => Vec::new(),
            _ if !own.is_empty() => own,
            (Some(shadow), Some(b), Some(a)) => {
                shadow.changed(b, a).unwrap_or_default().into_iter().map(|(_, p)| p).collect()
            }
            _ => Vec::new(),
        };

        let shell = matches!(event["tool_name"].as_str(), Some("Bash" | "PowerShell"));
        let command = event["tool_input"]["command"].as_str().unwrap_or("");
        for path in paths {
            let named = command.contains(path.as_str())
                || Path::new(&path)
                    .file_name()
                    .is_some_and(|n| command.contains(&*n.to_string_lossy()));

            touches.push(Touch {
                root: root.to_path_buf(),
                project: project.clone(),
                session: session.clone(),
                agent: event["agent"].as_str().unwrap_or("unknown").to_string(),
                step: i + 1,
                time,
                path,
                before: before.unwrap_or("").to_string(),
                // settled below, once we know who else was busy
                shared: shell && !named,
            });
        }
    }
    (touches, times)
}

/// A shell change only counts as shared if another session was active at the same moment.
pub fn settle(sessions: &[(Vec<Touch>, Vec<u64>)]) -> Vec<Touch> {
    let mut out = Vec::new();
    for (i, (touches, _)) in sessions.iter().enumerate() {
        for touch in touches {
            let mut touch = touch.clone();
            if touch.shared {
                touch.shared = sessions.iter().enumerate().any(|(j, (_, times))| {
                    j != i && times.iter().any(|t| t.abs_diff(touch.time) <= BUSY_MS)
                });
            }
            out.push(touch);
        }
    }
    out
}

pub fn all_touches(roots: &[PathBuf]) -> Vec<Touch> {
    let mut all = Vec::new();
    for root in roots {
        let shadow = Shadow::open(root);
        let sessions: Vec<_> = store::logs(root)
            .unwrap_or_default()
            .iter()
            .map(|log| session_touches(root, log, shadow.as_ref()))
            .collect();
        all.extend(settle(&sessions));
    }
    all.sort_by_key(|t| t.time);
    all
}

pub fn collisions(touches: &[Touch]) -> Vec<Collision> {
    let mut by_path: BTreeMap<&str, Vec<&Touch>> = BTreeMap::new();
    for touch in touches.iter().filter(|t| !t.shared) {
        by_path.entry(touch.path.as_str()).or_default().push(touch);
    }

    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for (path, mut list) in by_path {
        list.sort_by_key(|t| t.time);

        for (j, later) in list.iter().enumerate() {
            for earlier in &list[..j] {
                let same_folder = earlier.root == later.root;
                let limit = if same_folder { SAME_FOLDER_MS } else { OTHER_FOLDER_MS };
                let gap = later.time.saturating_sub(earlier.time);
                let other_actor = earlier.session != later.session || !same_folder;
                let key = (path, earlier.session.clone(), later.session.clone());

                if other_actor && gap <= limit && seen.insert(key) {
                    found.push(Collision {
                        path: path.to_string(),
                        first: Touch::clone(earlier),
                        second: Touch::clone(later),
                        gap_secs: gap / 1000,
                        same_folder,
                    });
                }
            }
        }
    }

    found.sort_by_key(|c| std::cmp::Reverse(c.second.time));
    found
}

fn side(touch: &Touch) -> Value {
    json!({ "agent": touch.agent, "project": touch.project, "step": touch.step })
}

pub fn collision_json(collisions: &[Collision]) -> Vec<Value> {
    collisions
        .iter()
        .map(|c| json!({
            "path": c.path,
            "a": side(&c.first),
            "b": side(&c.second),
            "gap": c.gap_secs,
            "folder": c.same_folder,
        }))
        .collect()
}

fn describe(c: &Collision) -> String {
    let who = |t: &Touch| format!("{} (step {})", t.agent, t.step);
    let place = if c.same_folder {
        String::new()
    } else {
        format!(" in different folders ({} and {}), likely to conflict on merge", c.first.project, c.second.project)
    };
    format!("{}: {} and {}, {}s apart{place}", c.path, who(&c.first), who(&c.second), c.gap_secs)
}

fn label(roots: &[PathBuf], touch: &Touch) -> String {
    if roots.len() > 1 { format!("{}/{}", touch.project, touch.path) } else { touch.path.clone() }
}

pub fn print(roots: &[PathBuf]) -> Result<()> {
    let touches = all_touches(roots);
    if touches.is_empty() {
        println!("No file changes recorded yet.");
        return Ok(());
    }

    let mut agents: BTreeMap<&str, (BTreeSet<&str>, BTreeSet<String>)> = BTreeMap::new();
    let mut files: BTreeMap<String, BTreeMap<&str, usize>> = BTreeMap::new();
    for touch in &touches {
        let entry = agents.entry(touch.agent.as_str()).or_default();
        entry.0.insert(touch.session.as_str());
        entry.1.insert(label(roots, touch));
        *files.entry(label(roots, touch)).or_default().entry(touch.agent.as_str()).or_default() += 1;
    }

    println!("Agents");
    for (agent, (sessions, paths)) in &agents {
        println!("  {agent:<10} {} sessions, {} files", sessions.len(), paths.len());
    }

    println!("\nWho changed what");
    for (path, owners) in files.iter().take(40) {
        let owners: Vec<String> = owners.iter().map(|(a, n)| format!("{a} x{n}")).collect();
        println!("  {path}  {}", owners.join(", "));
    }
    if files.len() > 40 {
        println!("  ...and {} more", files.len() - 40);
    }

    let shared = touches.iter().filter(|t| t.shared).count();
    if shared > 0 {
        println!("\n{shared} changes came from shell commands while another agent was active, so they aren't pinned on anyone.");
    }

    let found = collisions(&touches);
    println!("\nCollisions");
    if found.is_empty() {
        println!("  none");
    }
    for collision in &found {
        println!("  {}", describe(collision));
    }
    Ok(())
}

struct Row {
    agent: String,
    title: String,
    verified: String,
    flags: usize,
}

pub fn combined(roots: &[PathBuf], pr: bool) -> Result<()> {
    let mut rows = Vec::new();
    let mut sessions: BTreeMap<String, usize> = BTreeMap::new();

    for root in roots {
        let shadow = Shadow::open(root);
        for log in store::logs(root).unwrap_or_default() {
            let records = store::read(&log).unwrap_or_default();
            let agent = records
                .iter()
                .find_map(|r| r["event"]["agent"].as_str())
                .unwrap_or("unknown")
                .to_string();
            *sessions.entry(agent.clone()).or_default() += 1;

            for task in tasks::build(&records).iter().filter(|t| !t.steps.is_empty()) {
                let made = receipt::build(task, shadow.as_ref());
                rows.push(Row {
                    agent: agent.clone(),
                    title: short(&made.title, 70),
                    verified: made.verified.clone(),
                    flags: made.flags.len(),
                });
            }
        }
    }
    if rows.is_empty() {
        bail!("no tasks recorded yet, run `ai-agentdash init` and use an agent first");
    }

    let touches = all_touches(roots);
    let found = collisions(&touches);
    let mut files: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for touch in &touches {
        files.entry(touch.agent.as_str()).or_default().insert(label(roots, touch));
    }

    let mark = |v: &str| v.split(':').next().unwrap_or("").to_string();
    let verified = rows.iter().filter(|r| r.verified.starts_with("Yes")).count();
    let agents: Vec<String> = sessions
        .iter()
        .map(|(a, n)| format!("{a} ({n} {})", if *n == 1 { "session" } else { "sessions" }))
        .collect();
    let per_agent: Vec<String> = files.iter().map(|(a, f)| format!("{a} {}", f.len())).collect();

    let mut out = String::new();
    if pr {
        out.push_str("## Multi-agent summary\n\n");
        out.push_str(&format!("**Agents:** {}\n\n**Tasks** ({verified} of {} verified):\n", agents.join(", "), rows.len()));
        for row in &rows {
            out.push_str(&format!("- [{}] {} ({})\n", row.agent, row.title, mark(&row.verified)));
        }
        out.push_str(&format!("\n**Files changed:** {}\n", per_agent.join(", ")));
        if !found.is_empty() {
            out.push_str("\n**Collisions to check:**\n");
            for collision in &found {
                out.push_str(&format!("- {}\n", describe(collision)));
            }
        }
        out.push_str("\n_Summarised from the agents' logs by ai-agentdash._\n");
    } else {
        out.push_str(&format!("{:<11}{}\n", "Agents", agents.join(", ")));
        out.push_str(&format!("{:<11}{} total, {verified} verified\n", "Tasks", rows.len()));
        for row in &rows {
            let flags = if row.flags > 0 { format!(", {} flags", row.flags) } else { String::new() };
            out.push_str(&format!("           [{}] {}: {}{flags}\n", row.agent, row.title, mark(&row.verified)));
        }
        out.push_str(&format!("{:<11}{}\n", "Files", per_agent.join(", ")));
        out.push_str(&format!("{:<11}{}\n", "Collisions", if found.is_empty() { "none".to_string() } else { found.len().to_string() }));
        for collision in &found {
            out.push_str(&format!("           {}\n", describe(collision)));
        }
    }
    print!("{out}");
    Ok(())
}

type Plan = (Vec<(String, String, usize)>, Vec<(String, String)>);

/// Files safe to put back, and files skipped with the reason.
fn plan(touches: &[&Touch], agent: &str) -> Plan {
    let paths: BTreeSet<&str> = touches
        .iter()
        .filter(|t| t.agent == agent)
        .map(|t| t.path.as_str())
        .collect();

    let mut restore = Vec::new();
    let mut skipped = Vec::new();
    for path in paths {
        let mine: Vec<&Touch> = touches.iter().copied().filter(|t| t.path == path && t.agent == agent).collect();
        let Some(first) = mine.iter().min_by_key(|t| t.time).copied() else {
            continue;
        };
        let later = touches
            .iter()
            .copied()
            .find(|t| t.path == path && t.agent != agent && t.time >= first.time);

        if mine.iter().any(|t| t.shared) {
            skipped.push((path.to_string(), "changed by a command while another agent was active".to_string()));
        } else if let Some(other) = later {
            skipped.push((path.to_string(), format!("{} changed it afterwards", other.agent)));
        } else if first.before.is_empty() {
            skipped.push((path.to_string(), "no snapshot from before".to_string()));
        } else {
            restore.push((path.to_string(), first.before.clone(), first.step));
        }
    }
    (restore, skipped)
}

pub fn rewind_agent(roots: &[PathBuf], agent: &str, yes: bool) -> Result<()> {
    let touches = all_touches(roots);
    let mut plans = Vec::new();

    for root in roots {
        let Some(shadow) = Shadow::open(root) else {
            continue;
        };
        let here: Vec<&Touch> = touches.iter().filter(|t| &t.root == root).collect();
        let (restore, skipped) = plan(&here, agent);
        if !restore.is_empty() || !skipped.is_empty() {
            plans.push((root, shadow, restore, skipped));
        }
    }
    if plans.is_empty() {
        bail!("no recorded file changes by {agent}, check the name with `ai-agentdash team`");
    }

    let mut total = 0;
    for (root, _, restore, skipped) in &plans {
        let prefix = if roots.len() > 1 { format!("{}/", name_of(root)) } else { String::new() };
        for (path, _, step) in restore {
            println!("restore  {prefix}{path}  (to before {agent} step {step})");
            total += 1;
        }
        for (path, why) in skipped {
            println!("skip     {prefix}{path}  ({why})");
        }
    }
    if total == 0 {
        println!("Nothing is safe to put back.");
        return Ok(());
    }

    if history::confirm(yes)? {
        for (root, shadow, restore, _) in &plans {
            if restore.is_empty() {
                continue;
            }
            // saved first, so this can be undone too
            let now = shadow.snapshot()?;
            let place = if roots.len() > 1 { format!(" (run it in {})", root.display()) } else { String::new() };
            println!("Current state saved. To undo this: ai-agentdash rewind --to {now}{place}");
            for (path, before, _) in restore {
                shadow.restore(before, path)?;
            }
            shadow.snapshot()?;

            actions::log(root, "rewind-agent", agent, restore.len());
            println!("Done.");
        }
    }
    Ok(())
}

/// A file this record edited that another session edited in the last few minutes.
pub fn recent_collision(root: &Path, saved: &Value, log: &Path) -> Option<String> {
    let path = tool_paths(root, saved).into_iter().next()?;
    let now = saved["time"].as_u64()?;

    let touched = |records: &[Value]| {
        records.iter().rev().take(300).any(|r| {
            r["time"].as_u64().is_some_and(|t| t < now && now - t <= SAME_FOLDER_MS)
                && tool_paths(root, r).contains(&path)
        })
    };

    // this session was already there, so the first overlap has already been reported
    if touched(store::read(log).ok()?.as_slice()) {
        return None;
    }
    for other in store::logs(root).ok()? {
        if other.as_path() != log && touched(store::read(&other).ok()?.as_slice()) {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(agent: &str, session: &str, path: &str, time: u64, shared: bool) -> Touch {
        Touch {
            root: PathBuf::from("/p"),
            project: "p".into(),
            session: session.into(),
            agent: agent.into(),
            step: 1,
            time,
            path: path.into(),
            before: format!("snap-{agent}-{time}"),
            shared,
        }
    }

    #[test]
    fn finds_two_agents_on_one_file() {
        let touches = [
            touch("claude", "s1", "src/a.ts", 1_000, false),
            touch("codex", "s2", "src/a.ts", 41_000, false),
            touch("codex", "s2", "src/b.ts", 50_000, false),
            touch("claude", "s1", "src/c.ts", 900_000, false),
            touch("codex", "s2", "src/c.ts", 10_000, false),
        ];
        let found = collisions(&touches);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "src/a.ts");
        assert_eq!(found[0].gap_secs, 40);
    }

    #[test]
    fn shared_shell_changes_are_not_blamed() {
        let touches = [
            touch("claude", "s1", "src/a.ts", 1_000, false),
            touch("codex", "s2", "src/a.ts", 2_000, true),
        ];
        assert!(collisions(&touches).is_empty());
    }

    #[test]
    fn undo_one_agent_keeps_the_other_agents_files() {
        let touches = [
            touch("claude", "s1", "src/a.ts", 1_000, false),
            touch("codex", "s2", "src/a.ts", 5_000, false),
            touch("codex", "s2", "src/b.ts", 6_000, false),
            touch("claude", "s1", "src/c.ts", 7_000, false),
        ];
        let refs: Vec<&Touch> = touches.iter().collect();

        let (restore, skipped) = plan(&refs, "claude");
        assert_eq!(restore.len(), 1);
        assert_eq!(restore[0].0, "src/c.ts");
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].1.contains("codex"));
    }

    #[test]
    fn paths_are_relative_to_the_project() {
        assert_eq!(relative(Path::new("/p"), "/p/src/../src/a.ts"), "src/a.ts");
        assert_eq!(relative(Path::new("/p"), "src/a.ts"), "src/a.ts");
    }
}
