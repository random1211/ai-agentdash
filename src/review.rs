use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::receipt::{self, DOCS, SENSITIVE};
use crate::rules::{self, Severity};
use crate::shadow::Shadow;
use crate::tasks::short;
use crate::{history, store, team};

const EXTRA_SENSITIVE: [&str; 8] = ["auth", "login", "payment", "billing", "migration", "secret", "permission", "password"];

#[derive(Default)]
pub struct Facts {
    pub steps: usize,
    pub critical: usize,
    pub high: usize,
    pub medium: usize,
    pub sensitive: bool,
    /// Some(true): changed after the last passing check. None: no check ever passed.
    pub after_check: Option<bool>,
    pub lines: u32,
    pub test_file: bool,
    pub doc: bool,
    pub deleted: bool,
    pub tests_changed: bool,
}

pub fn score(f: &Facts) -> (u32, Vec<String>) {
    if f.doc {
        return (0, vec!["documentation".to_string()]);
    }
    let mut points = 0;
    let mut why = Vec::new();

    if f.critical > 0 {
        points += 5 * f.critical.min(2) as u32;
        why.push(format!("{} critical flag(s)", f.critical));
    }
    if f.high > 0 {
        points += 3 * f.high.min(2) as u32;
        why.push(format!("{} high flag(s)", f.high));
    }
    if f.medium > 0 {
        points += 1;
        why.push(format!("{} lesser flag(s)", f.medium));
    }
    if f.sensitive {
        points += 2;
        why.push("config, auth or build file".to_string());
    }
    match f.after_check {
        Some(true) => {
            points += 2;
            why.push("changed after the last passing check".to_string());
        }
        None if !f.test_file => {
            points += 1;
            why.push("no passing test run in the session".to_string());
        }
        _ => {}
    }
    if f.steps >= 3 {
        points += 1;
        why.push(format!("edited in {} steps", f.steps));
    }
    if f.lines >= 100 {
        points += 1;
        why.push(format!("{} lines changed", f.lines));
    }
    if !f.test_file && !f.tests_changed {
        points += 1;
        why.push("no test file changed".to_string());
    }
    if f.deleted {
        points += 1;
        why.push("deleted".to_string());
    }
    (points, why)
}

pub fn run(project: &Path) -> Result<()> {
    let log = store::logs(project)?.into_iter().next().context("no sessions recorded yet")?;
    let records = store::read(&log)?;
    let shadow = Shadow::open(project);
    let (touches, _) = team::session_touches(project, &log, shadow.as_ref());
    if touches.is_empty() {
        println!("No file changes in the latest session.");
        return Ok(());
    }

    let steps: Vec<&serde_json::Value> = history::steps(&records).collect();
    let last_pass = steps
        .iter()
        .enumerate()
        .filter(|(_, r)| receipt::is_verify(r) && !receipt::failed(r))
        .map(|(i, _)| i + 1)
        .max();

    let mut severities: BTreeMap<usize, Vec<Severity>> = BTreeMap::new();
    for (i, record) in steps.iter().enumerate() {
        for flag in rules::check(record) {
            severities.entry(i + 1).or_default().push(flag.severity);
        }
    }

    let mut facts: BTreeMap<String, Facts> = BTreeMap::new();
    let mut last_step: BTreeMap<String, usize> = BTreeMap::new();
    for touch in &touches {
        let entry = facts.entry(touch.path.clone()).or_default();
        entry.steps += 1;
        let last = last_step.entry(touch.path.clone()).or_default();
        *last = (*last).max(touch.step);

        for severity in severities.get(&touch.step).into_iter().flatten() {
            match severity {
                Severity::Critical => entry.critical += 1,
                Severity::High => entry.high += 1,
                _ => entry.medium += 1,
            }
        }
    }

    let (first, last) = (steps.first().and_then(|r| r["before"].as_str()), steps.iter().rev().find(|r| r["independent"] != true).and_then(|r| r["after"].as_str()));
    let (sizes, states) = match (&shadow, first, last) {
        (Some(shadow), Some(a), Some(b)) => (shadow.numstat(a, b), shadow.changed(a, b).unwrap_or_default()),
        _ => (Vec::new(), Vec::new()),
    };
    let sizes: BTreeMap<String, u32> = sizes.into_iter().map(|(p, added, removed)| (p, added + removed)).collect();
    let deleted: Vec<&str> = states.iter().filter(|(s, _)| *s == 'D').map(|(_, p)| p.as_str()).collect();

    for (path, entry) in facts.iter_mut() {
        let lower = path.to_lowercase();
        entry.test_file = lower.contains("test") || lower.contains("spec");
        entry.doc = DOCS.iter().any(|ext| lower.ends_with(ext));
        entry.sensitive = SENSITIVE.iter().chain(EXTRA_SENSITIVE.iter()).any(|word| lower.contains(word));
        entry.lines = sizes.get(path).copied().unwrap_or(0);
        entry.deleted = deleted.contains(&path.as_str());
        entry.after_check = last_pass.map(|pass| last_step.get(path).copied().unwrap_or(0) > pass);
    }
    let tests_changed = facts.values().any(|f| f.test_file);
    for entry in facts.values_mut() {
        entry.tests_changed = tests_changed;
    }

    let mut ranked: Vec<(u32, &String, Vec<String>)> = facts
        .iter()
        .map(|(path, f)| {
            let (points, why) = score(f);
            (points, path, why)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));

    let groups = [("Read carefully", 5u32, u32::MAX), ("Worth a look", 2, 4), ("Low risk", 0, 1)];
    for (title, low, high) in groups {
        let rows: Vec<&(u32, &String, Vec<String>)> = ranked.iter().filter(|r| r.0 >= low && r.0 <= high).collect();
        if rows.is_empty() {
            continue;
        }
        println!("{title} ({})", rows.len());
        if low == 0 {
            let names: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
            println!("  {}", short(&names.join(", "), 200));
            continue;
        }
        for (_, path, why) in rows {
            let reasons: Vec<&str> = why.iter().take(3).map(String::as_str).collect();
            println!("  {:<34} {}", short(path, 34), reasons.join("; "));
        }
    }
    println!("\nThis is a reading order built from flags, check results, size and churn in the log. It is not a verdict on the code.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flagged_config_outranks_a_covered_small_file() {
        let risky = Facts { critical: 1, sensitive: true, after_check: None, ..Default::default() };
        let safe = Facts { steps: 1, after_check: Some(false), tests_changed: true, ..Default::default() };

        assert!(score(&risky).0 >= 5);
        assert_eq!(score(&safe).0, 0);
    }

    #[test]
    fn docs_are_never_urgent() {
        let doc = Facts { doc: true, critical: 3, ..Default::default() };
        assert_eq!(score(&doc).0, 0);
    }

    #[test]
    fn edits_after_the_last_check_count() {
        let late = Facts { after_check: Some(true), tests_changed: true, ..Default::default() };
        let (points, why) = score(&late);

        assert_eq!(points, 2);
        assert!(why[0].contains("after the last passing check"));
    }
}
