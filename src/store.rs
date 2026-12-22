use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{history, rules, score};

/// Session logs, newest first.
pub fn logs(project: &Path) -> Result<Vec<PathBuf>> {
    let mut logs: Vec<PathBuf> = fs::read_dir(project.join(".agentdash"))
        .context("nothing recorded here yet, run `ai-agentdash init` first")?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        // the undo log lives here too, and is not a session
        .filter(|path| path.file_name().is_some_and(|name| name != "actions.jsonl"))
        .collect();

    logs.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    logs.reverse();
    Ok(logs)
}

pub fn read(path: &Path) -> Result<Vec<Value>> {
    // a half written last line is possible, so skip anything that won't parse
    Ok(fs::read_to_string(path)?
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

pub fn latest(project: &Path) -> Result<Vec<Value>> {
    read(logs(project)?.first().context("no sessions recorded yet")?)
}

/// Any session whose id starts with `id`.
pub fn session(project: &Path, id: &str) -> Result<Vec<Value>> {
    let found = logs(project)?.into_iter().find(|path| {
        path.file_stem()
            .is_some_and(|name| name.to_string_lossy().starts_with(id))
    });
    read(&found.with_context(|| format!("no session starting with {id}"))?)
}

pub fn print_all(project: &Path) -> Result<()> {
    for path in logs(project)? {
        let records = read(&path)?;
        let flags: Vec<_> = records.iter().flat_map(rules::check).collect();
        let agent = records
            .first()
            .and_then(|r| r["event"]["agent"].as_str())
            .unwrap_or("unknown");

        println!(
            "{}  {agent:<9} {:>4} steps  {:>3} flags  grade {}",
            path.file_stem().unwrap_or_default().to_string_lossy(),
            history::steps(&records).count(),
            flags.len(),
            score::grade(score::score(&flags)),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_undo_log_is_not_a_session() {
        let root = std::env::temp_dir().join(format!("agentdash-store-{}", std::process::id()));
        let dir = root.join(".agentdash");
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("abc.jsonl"), "{}\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(dir.join("actions.jsonl"), "{}\n").unwrap();

        let found = logs(&root).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("abc.jsonl"));
        fs::remove_dir_all(root).unwrap();
    }
}
