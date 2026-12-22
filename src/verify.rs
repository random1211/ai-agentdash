use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::shadow::Shadow;
use crate::{config, history, mask, store};

pub struct Outcome {
    pub code: Option<i32>,
    pub output: String,
    pub secs: u64,
    pub timed_out: bool,
}

/// A best guess at how this project runs its tests.
pub fn detect(root: &Path) -> Option<String> {
    let has = |name: &str| root.join(name).exists();

    if let Ok(text) = fs::read_to_string(root.join("package.json")) {
        let script = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|json| json["scripts"]["test"].as_str().map(str::to_string))
            .unwrap_or_default();
        // npm's placeholder exits with an error on purpose
        if !script.is_empty() && !script.contains("no test specified") {
            let runner = if has("pnpm-lock.yaml") {
                "pnpm"
            } else if has("yarn.lock") {
                "yarn"
            } else {
                "npm"
            };
            return Some(format!("{runner} test"));
        }
    }
    if has("Cargo.toml") {
        return Some("cargo test".to_string());
    }
    if has("go.mod") {
        return Some("go test ./...".to_string());
    }
    if has("pytest.ini") || has("conftest.py") || has("pyproject.toml") {
        return Some("python -m pytest -q".to_string());
    }
    let makefile = fs::read_to_string(root.join("Makefile")).unwrap_or_default();
    if makefile.lines().any(|line| line.starts_with("test:")) {
        return Some("make test".to_string());
    }
    None
}

pub fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        text.chars().skip(count - max).collect()
    }
}

fn pump<R: Read + Send + 'static>(source: R, sink: Arc<Mutex<String>>, echo: bool) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(source);
        let mut line = Vec::new();
        loop {
            line.clear();
            // bytes, not text, so a stray non-UTF-8 byte can't end the reading early
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&line).into_owned();
            if echo {
                print!("{text}");
                let _ = io::stdout().flush();
            }
            if let Ok(mut all) = sink.lock() {
                all.push_str(&text);
                if all.len() > 200_000 {
                    let from = all.len() - 100_000;
                    let cut = (from..all.len()).find(|i| all.is_char_boundary(*i)).unwrap_or(all.len());
                    all.drain(..cut);
                }
            }
        }
    })
}

/// Runs a shell command, showing its output as it comes and keeping a copy.
pub fn run_command(dir: &Path, command: &str, timeout: Duration, echo: bool) -> Result<Outcome> {
    // on Windows the command goes through as typed, so quotes in it survive
    #[cfg(windows)]
    let mut shell = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.arg("/C").raw_arg(command);
        c
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    shell.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let start = Instant::now();
    let mut child = shell.spawn().with_context(|| format!("couldn't start `{command}`"))?;
    let collected = Arc::new(Mutex::new(String::new()));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(pump(out, Arc::clone(&collected), echo));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(pump(err, Arc::clone(&collected), echo));
    }

    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };

    // a program the test run left behind can hold the pipes open, so don't wait for it forever
    for _ in 0..40 {
        if readers.iter().all(|r| r.is_finished()) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let output = collected.lock().map(|all| all.clone()).unwrap_or_default();

    Ok(Outcome { code: status.and_then(|s| s.code()), output, secs: start.elapsed().as_secs(), timed_out })
}

/// A command from the rules file is something a cloned repo could plant, so ask once.
fn approved(project: &Path, command: &str, yes: bool) -> Result<bool> {
    let marker = project.join(".agentdash/verify.approved");
    if fs::read_to_string(&marker).is_ok_and(|saved| saved.trim() == command) {
        return Ok(true);
    }
    println!("The rules file in this project wants to run:\n\n  {command}\n");
    if !history::confirm(yes)? {
        return Ok(false);
    }
    fs::create_dir_all(project.join(".agentdash"))?;
    fs::write(marker, command)?;
    Ok(true)
}

fn record(
    project: &Path,
    command: &str,
    outcome: &Outcome,
    passed: bool,
    snapshots: Option<(String, String)>,
) -> Result<usize> {
    let log = store::logs(project)
        .ok()
        .and_then(|logs| logs.into_iter().next())
        .unwrap_or_else(|| project.join(".agentdash/manual.jsonl"));
    let before = store::read(&log).unwrap_or_default();
    let agent = before.iter().find_map(|r| r["event"]["agent"].as_str()).unwrap_or("you").to_string();
    let session = log.file_stem().unwrap_or_default().to_string_lossy().to_string();

    let mut event = json!({
        "hook_event_name": if passed { "PostToolUse" } else { "PostToolUseFailure" },
        "session_id": session,
        "agent": agent,
        "tool_name": "Bash",
        "tool_input": { "command": command },
        "tool_response": tail(&outcome.output, 4000),
    });
    let secrets = mask::scrub(&mut event);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);

    let mut line = json!({
        "time": time,
        "root": project.display().to_string(),
        "secrets": secrets,
        "event": event,
        "independent": true,
        "exit_code": outcome.code,
    });
    if let Some((from, to)) = snapshots {
        line["before"] = json!(from);
        line["after"] = json!(to);
    }

    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    let text = format!("{line}\n");
    OpenOptions::new().create(true).append(true).open(&log)?.write_all(text.as_bytes())?;

    Ok(history::steps(&store::read(&log).unwrap_or_default()).count())
}

/// Runs the project's tests, records the result as a step and says whether they passed.
pub fn run(project: &Path, cmd: Option<String>, timeout: u64, yes: bool) -> Result<bool> {
    let from_rules;
    let command = match cmd {
        Some(command) => {
            from_rules = false;
            command
        }
        None => match config::load(project).verify {
            Some(command) => {
                from_rules = true;
                command
            }
            None => {
                from_rules = false;
                detect(project).context(
                    "couldn't tell how to test this project, pass --cmd \"...\" or add `verify | your command` to .agentdashrules",
                )?
            }
        },
    };
    if from_rules && !approved(project, &command, yes)? {
        bail!("not approved, so nothing was run");
    }

    println!("Running: {command}\n");
    let shadow = Shadow::open(project);
    let before = shadow.as_ref().and_then(|s| s.snapshot().ok());
    let outcome = run_command(project, &command, Duration::from_secs(timeout), true)?;
    let after = shadow.as_ref().and_then(|s| s.snapshot().ok());

    let passed = outcome.code == Some(0) && !outcome.timed_out;
    let step = record(project, &command, &outcome, passed, before.zip(after))?;

    if passed {
        println!("\nPassed in {}s. Recorded as step {step}, so receipts, `commit` and `compare` count it as a check.", outcome.secs);
    } else if outcome.timed_out {
        println!("\nStopped after {timeout}s and recorded as a failed check at step {step}.");
    } else {
        let code = outcome.code.map_or("none".to_string(), |c| c.to_string());
        println!("\nFailed (exit code {code}) after {}s. Recorded as step {step}.", outcome.secs);
    }
    Ok(passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("agentdash-verify-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn guesses_the_test_command() {
        let node = folder("node");
        fs::write(node.join("package.json"), r#"{"scripts":{"test":"vitest run"}}"#).unwrap();
        fs::write(node.join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(detect(&node).as_deref(), Some("pnpm test"));

        let placeholder = folder("placeholder");
        fs::write(placeholder.join("package.json"), r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#).unwrap();
        assert_eq!(detect(&placeholder), None);

        let rust = folder("rust");
        fs::write(rust.join("Cargo.toml"), "").unwrap();
        assert_eq!(detect(&rust).as_deref(), Some("cargo test"));

        let make = folder("make");
        fs::write(make.join("Makefile"), "build:\n\tcc x.c\n\ntest:\n\t./run\n").unwrap();
        assert_eq!(detect(&make).as_deref(), Some("make test"));
    }

    #[test]
    fn keeps_the_end_of_long_output() {
        assert_eq!(tail("abcdef", 3), "def");
        assert_eq!(tail("ab", 3), "ab");
    }

    #[test]
    fn reports_exit_codes_and_output() {
        let dir = folder("run");
        let ok = run_command(&dir, "echo hello", Duration::from_secs(20), false).unwrap();
        assert_eq!(ok.code, Some(0));
        assert!(ok.output.contains("hello"));

        let bad = run_command(&dir, "exit 3", Duration::from_secs(20), false).unwrap();
        assert_eq!(bad.code, Some(3));
        assert!(!bad.timed_out);
    }

    #[cfg(unix)]
    #[test]
    fn stops_a_run_that_takes_too_long() {
        let dir = folder("slow");
        let outcome = run_command(&dir, "sleep 5", Duration::from_millis(300), false).unwrap();
        assert!(outcome.timed_out);
        assert_eq!(outcome.code, None);
    }
}
