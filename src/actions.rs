use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// Notes which agent's work was put back, for the scorecard. Never fails the command.
pub fn log(project: &Path, kind: &str, agent: &str, files: usize) {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let line = format!("{}\n", json!({ "time": time, "kind": kind, "agent": agent, "files": files }));

    let dir = project.join(".agentdash");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(dir.join("actions.jsonl")) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn read(project: &Path) -> Vec<Value> {
    fs::read_to_string(project.join(".agentdash/actions.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
