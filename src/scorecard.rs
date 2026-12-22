use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{bail, Result};

use crate::rules::Severity;
use crate::shadow::Shadow;
use crate::{actions, receipt, store, tasks};

#[derive(Default)]
pub struct Stats {
    pub sessions: usize,
    pub tasks: usize,
    pub code_tasks: usize,
    pub yes: usize,
    pub serious: usize,
    pub loops: usize,
    pub undone: usize,
}

pub fn tally(stats: &mut Stats, verified: &str, serious: usize, loops: usize) {
    stats.tasks += 1;
    if !verified.starts_with("Nothing") {
        stats.code_tasks += 1;
    }
    if verified.starts_with("Yes") {
        stats.yes += 1;
    }
    stats.serious += serious;
    stats.loops += loops;
}

pub fn percent(part: usize, whole: usize) -> String {
    if whole == 0 {
        "n/a".to_string()
    } else {
        format!("{}%", (part * 100 + whole / 2) / whole)
    }
}

pub fn run(roots: &[PathBuf]) -> Result<()> {
    let mut agents: BTreeMap<String, Stats> = BTreeMap::new();

    for root in roots {
        let shadow = Shadow::open(root);
        for log in store::logs(root).unwrap_or_default() {
            let records = store::read(&log).unwrap_or_default();
            let name = records
                .iter()
                .find_map(|r| r["event"]["agent"].as_str())
                .unwrap_or("unknown")
                .to_string();
            let stats = agents.entry(name).or_default();
            stats.sessions += 1;

            for task in tasks::build(&records).iter().filter(|t| !t.steps.is_empty()) {
                let made = receipt::build(task, shadow.as_ref());
                let serious = made
                    .flags
                    .iter()
                    .filter(|f| matches!(f.severity, Severity::Critical | Severity::High))
                    .count();
                let loops = made.trouble.iter().filter(|t| t.contains("failed")).count();
                tally(stats, &made.verified, serious, loops);
            }
        }
        for action in actions::read(root) {
            if let Some(name) = action["agent"].as_str() {
                agents.entry(name.to_string()).or_default().undone += 1;
            }
        }
    }
    if agents.values().all(|s| s.tasks == 0) {
        bail!("no tasks recorded yet, use an agent in a project that has been set up with `ai-agentdash init`");
    }

    println!("{:<11}{:<10}{:<7}{:<10}{:<20}{:<13}{}", "Agent", "Sessions", "Tasks", "Verified", "Serious flags/task", "Stuck loops", "Undone");
    for (name, s) in &agents {
        // a rate from a handful of tasks says little, so mark it
        let star = if s.code_tasks < 5 { "*" } else { "" };
        let serious = if s.tasks == 0 { "n/a".to_string() } else { format!("{:.1}", s.serious as f64 / s.tasks as f64) };
        println!(
            "{:<11}{:<10}{:<7}{:<10}{:<20}{:<13}{}",
            name,
            s.sessions,
            s.tasks,
            format!("{}{star}", percent(s.yes, s.code_tasks)),
            serious,
            s.loops,
            s.undone,
        );
    }

    let rated: Vec<(&String, &Stats)> = agents.iter().filter(|(_, s)| s.code_tasks >= 5).collect();
    if rated.len() >= 2 {
        let best = rated.iter().max_by_key(|(_, s)| s.yes * 1000 / s.code_tasks).map(|(n, _)| n.as_str());
        println!("\nMost often verified: {}", best.unwrap_or("n/a"));
    }
    println!("\n* fewer than 5 tasks with code changes, so the rate says little.");
    println!("Undone counts the times you used undo or rewind on that agent's work. Verified means a test or build passed after the last edit.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_code_tasks_for_the_verified_rate() {
        let mut stats = Stats::default();
        tally(&mut stats, "Yes: `npm test` passed", 0, 0);
        tally(&mut stats, "No: no tests or build were run", 1, 0);
        tally(&mut stats, "Nothing to verify, no code changes", 0, 0);

        assert_eq!((stats.tasks, stats.code_tasks, stats.yes), (3, 2, 1));
        assert_eq!(percent(stats.yes, stats.code_tasks), "50%");
        assert_eq!(percent(0, 0), "n/a");
    }
}
