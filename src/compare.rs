use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::receipt::{self, Receipt};
use crate::rules::Severity;
use crate::shadow::Shadow;
use crate::store;
use crate::tasks::{self, short, Task};
use crate::team;

/// What the verdict looks at, kept apart from the receipt so it is easy to test.
pub struct Facts {
    pub verified: String,
    pub critical: usize,
    pub high: usize,
    pub medium: usize,
    pub loops: usize,
    pub hints: usize,
}

impl Facts {
    fn of(receipt: &Receipt) -> Self {
        let count = |s: Severity| receipt.flags.iter().filter(|f| f.severity == s).count();
        Self {
            verified: receipt.verified.clone(),
            critical: count(Severity::Critical),
            high: count(Severity::High),
            medium: count(Severity::Medium) + count(Severity::Low),
            loops: receipt.trouble.iter().filter(|t| t.contains("failed")).count(),
            hints: receipt.scope.len(),
        }
    }
}

struct Attempt {
    label: String,
    root: PathBuf,
    steps: usize,
    secs: u64,
    receipt: Receipt,
}

/// `../folder` or `../folder:3` for one task of that folder.
fn split(spec: &str) -> (&str, Option<usize>) {
    match spec.rsplit_once(':') {
        Some((path, n)) if path.len() > 1 && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
            (path, n.parse().ok())
        }
        _ => (spec, None),
    }
}

fn attempt(base: &Path, spec: &str) -> Result<Attempt> {
    let (path, task) = split(spec);
    let root = team::clean(&base.join(path));
    let records = store::latest(&root)
        .with_context(|| format!("no recorded session in {}, run `ai-agentdash init` there first", root.display()))?;
    let all = tasks::build(&records);
    let shadow = Shadow::open(&root);

    let (prompt, snapshot, steps): (Option<String>, Option<&str>, Vec<(usize, &Value)>) = match task {
        Some(n) => {
            let found = all
                .get(n.wrapping_sub(1))
                .with_context(|| format!("{} has no task {n}", root.display()))?;
            (found.prompt.clone(), found.base, found.steps.clone())
        }
        None => (
            all.iter().find_map(|t| t.prompt.clone()),
            all.first().and_then(|t| t.base),
            all.iter().flat_map(|t| t.steps.iter().copied()).collect(),
        ),
    };
    if steps.is_empty() {
        bail!("{} has no tool calls recorded yet", root.display());
    }

    let times: Vec<u64> = steps.iter().filter_map(|(_, r)| r["time"].as_u64()).collect();
    let secs = match (times.iter().min(), times.iter().max()) {
        (Some(first), Some(last)) => (last - first) / 1000,
        _ => 0,
    };
    let agent = steps[0].1["event"]["agent"].as_str().unwrap_or("unknown").to_string();
    let count = steps.len();

    let combined = Task { number: task.unwrap_or(1), prompt, base: snapshot, steps };
    let receipt = receipt::build(&combined, shadow.as_ref());

    Ok(Attempt { label: format!("{spec} ({agent})"), root, steps: count, secs, receipt })
}

fn rank(verified: &str) -> i32 {
    if verified.starts_with("Yes") {
        2
    } else if verified.starts_with("Nothing") {
        1
    } else if verified.starts_with("Failing") {
        -1
    } else {
        0
    }
}

fn points(f: &Facts) -> i32 {
    let checks = match rank(&f.verified) {
        2 => 4,
        1 => 0,
        0 => -2,
        _ => -4,
    };
    checks
        - (f.critical as i32 * 4).min(8)
        - (f.high as i32 * 2).min(6)
        - (f.medium as i32).min(3)
        - (f.loops as i32).min(2)
        - (f.hints as i32).min(3)
}

fn word(verified: &str) -> &str {
    verified.split(':').next().unwrap_or("")
}

pub fn verdict(a: &Facts, b: &Facts) -> String {
    let (pa, pb) = (points(a), points(b));
    if (pa - pb).abs() < 2 {
        return "Too close to call from the logs. Read the files that differ.".to_string();
    }

    let (win, lose, name) = if pa > pb { (a, b, "A") } else { (b, a, "B") };
    let mut why = Vec::new();
    if rank(&win.verified) > rank(&lose.verified) {
        why.push(format!("its checks are better ({} vs {})", word(&win.verified), word(&lose.verified)));
    }
    let (serious_win, serious_lose) = (win.critical + win.high, lose.critical + lose.high);
    if serious_win < serious_lose {
        why.push(format!("fewer serious flags ({serious_win} vs {serious_lose})"));
    }
    if win.loops < lose.loops {
        why.push(format!("fewer stuck loops ({} vs {})", win.loops, lose.loops));
    }
    if win.hints < lose.hints {
        why.push(format!("fewer files outside the request ({} vs {})", win.hints, lose.hints));
    }
    if why.is_empty() {
        why.push("a better overall score".to_string());
    }
    format!("Suggested: {name}, because {}.", why.join(", "))
}

fn duration(secs: u64) -> String {
    format!("{}m {:02}s", secs / 60, secs % 60)
}

fn row(label: &str, a: String, b: String) {
    println!("{label:<10}{:<40}{}", short(&a, 38), short(&b, 38));
}

pub fn run(project: &Path, one: &str, two: &str) -> Result<()> {
    let a = attempt(project, one)?;
    let b = attempt(project, two)?;
    let (ra, rb) = (&a.receipt, &b.receipt);

    println!("{:<10}{:<40}{}", "", format!("A: {}", short(&a.label, 36)), format!("B: {}", short(&b.label, 36)));
    row("Task", ra.title.clone(), rb.title.clone());
    row("Steps", a.steps.to_string(), b.steps.to_string());
    row("Time", duration(a.secs), duration(b.secs));

    let files = |r: &Receipt| {
        let stat = if r.stat.is_empty() { String::new() } else { format!(" ({})", r.stat) };
        format!("{}{stat}", r.changed.len())
    };
    row("Files", files(ra), files(rb));
    row("Verified", ra.verified.clone(), rb.verified.clone());

    let (fa, fb) = (Facts::of(ra), Facts::of(rb));
    let flags = |r: &Receipt, f: &Facts| {
        let serious = f.critical + f.high;
        if serious > 0 { format!("{}, {serious} serious", r.flags.len()) } else { r.flags.len().to_string() }
    };
    row("Flags", flags(ra, &fa), flags(rb, &fb));
    row(
        "Trouble",
        ra.trouble.first().cloned().unwrap_or_else(|| "none".to_string()),
        rb.trouble.first().cloned().unwrap_or_else(|| "none".to_string()),
    );

    let in_a: BTreeMap<&str, char> = ra.changed.iter().map(|(s, p)| (p.as_str(), *s)).collect();
    let in_b: BTreeMap<&str, char> = rb.changed.iter().map(|(s, p)| (p.as_str(), *s)).collect();
    let both: Vec<&str> = in_a.keys().filter(|p| in_b.contains_key(*p)).copied().collect();
    let differ: Vec<&str> = both
        .iter()
        .copied()
        .filter(|p| fs::read(a.root.join(p)).ok() != fs::read(b.root.join(p)).ok())
        .collect();

    println!("\nBoth changed {} files: {} identical, {} different", both.len(), both.len() - differ.len(), differ.len());
    for path in differ.iter().take(10) {
        println!("  differs  {path}");
    }
    for (name, own, other) in [("A", &in_a, &in_b), ("B", &in_b, &in_a)] {
        let only: Vec<&str> = own.keys().filter(|p| !other.contains_key(*p)).copied().take(8).collect();
        if !only.is_empty() {
            println!("Only {name} changed: {}", only.join(", "));
        }
    }

    println!("\n{}", verdict(&fa, &fb));
    println!("That is a suggestion from the logs, not a judgment of the code. Read the files that differ before you merge.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(verified: &str, critical: usize) -> Facts {
        Facts { verified: verified.into(), critical, high: 0, medium: 0, loops: 0, hints: 0 }
    }

    #[test]
    fn prefers_the_verified_clean_attempt() {
        let text = verdict(&facts("Yes: `npm test` passed", 0), &facts("No: no tests or build were run", 1));

        assert!(text.starts_with("Suggested: A"));
        assert!(text.contains("checks are better (Yes vs No)"));
        assert!(text.contains("fewer serious flags (0 vs 1)"));
    }

    #[test]
    fn says_so_when_it_cannot_tell() {
        assert!(verdict(&facts("Yes: ok", 0), &facts("Yes: ok", 0)).starts_with("Too close"));
    }

    #[test]
    fn reads_task_numbers_but_not_windows_drives() {
        assert_eq!(split("../try:3"), ("../try", Some(3)));
        assert_eq!(split("C:\\work\\try"), ("C:\\work\\try", None));
        assert_eq!(split("."), (".", None));
    }
}
