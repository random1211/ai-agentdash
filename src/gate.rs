use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

use crate::receipt::{self, DOCS};
use crate::rules::{self, Severity};
use crate::shadow::Shadow;
use crate::tasks::short;
use crate::{history, store, team, verify};

const MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;
const MARKER: &str = "installed by ai-agentdash";

pub struct Found {
    pub step: usize,
    pub severity: Severity,
    pub text: String,
    pub paths: Vec<String>,
}

/// Splits what was found into problems that stop a commit and things worth knowing.
pub fn judge(found: &[Found], verified: &str, staged: Option<&BTreeSet<String>>, strict: bool) -> (Vec<String>, Vec<String>) {
    let mut block = Vec::new();
    let mut warn = Vec::new();

    for item in found {
        let related = staged.is_none_or(|set| item.paths.iter().any(|p| set.contains(p)));
        let serious = match item.severity {
            Severity::Critical => true,
            Severity::High => strict,
            _ => false,
        };
        let line = format!("step {}: {}", item.step, item.text);

        if serious && related {
            block.push(line);
        } else if matches!(item.severity, Severity::Critical | Severity::High) {
            warn.push(line);
        }
    }

    if verified.starts_with("Failing:") {
        block.push(format!("checks are failing: {verified}"));
    } else if strict && (verified.starts_with("No:") || verified.starts_with("Stale:")) {
        block.push(format!("code changed without a passing check: {verified}"));
    }
    (block, warn)
}

fn staged_files(project: &Path) -> Result<BTreeSet<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(["diff", "--cached", "--name-only", "--relative", "-z"])
        .output()
        .context("couldn't run git, is it installed?")?;
    if !out.status.success() {
        bail!("couldn't read the staged files: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

fn is_doc(path: &str) -> bool {
    let lower = path.to_lowercase();
    DOCS.iter().any(|ext| lower.ends_with(ext))
}

/// True when nothing stops the commit.
pub fn run(project: &Path, strict: bool, staged_only: bool, verify_first: bool) -> Result<bool> {
    // if you asked for the tests and they fail or can't run, that alone stops the commit
    if verify_first {
        match verify::run(project, None, 600, false) {
            Ok(true) => println!(),
            Ok(false) => {
                println!("\nBlocked, the checks just failed.");
                return Ok(false);
            }
            Err(err) => {
                println!("Blocked, the checks couldn't be run: {err:#}");
                return Ok(false);
            }
        }
    }

    let Some(log) = store::logs(project).ok().and_then(|logs| logs.into_iter().next()) else {
        println!("No recorded session here, so there is nothing to check.");
        return Ok(true);
    };
    let records = store::read(&log)?;

    // a session from days ago shouldn't hold up a person's own commit
    let newest = records.iter().filter_map(|r| r["time"].as_u64()).max().unwrap_or(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    if staged_only && now.saturating_sub(newest) > MAX_AGE_MS {
        println!("The latest agent session is more than a day old, so it isn't checked.");
        return Ok(true);
    }

    let staged = if staged_only { Some(staged_files(project)?) } else { None };
    let shadow = Shadow::open(project);
    let (touches, _) = team::session_touches(project, &log, shadow.as_ref());
    let steps: Vec<&serde_json::Value> = history::steps(&records).collect();

    let mut found = Vec::new();
    for (i, record) in steps.iter().enumerate() {
        let paths: Vec<String> = touches.iter().filter(|t| t.step == i + 1).map(|t| t.path.clone()).collect();
        for flag in rules::check(record) {
            found.push(Found {
                step: i + 1,
                severity: flag.severity,
                text: format!("{}: {}", flag.title, short(&flag.detail, 80)),
                paths: paths.clone(),
            });
        }
    }

    let numbered: Vec<(usize, &serde_json::Value)> = steps.iter().enumerate().map(|(i, r)| (i + 1, *r)).collect();
    let code_staged = staged
        .as_ref()
        .is_none_or(|set| touches.iter().any(|t| set.contains(&t.path) && !is_doc(&t.path)));
    let verified = if code_staged {
        receipt::verified(&numbered)
    } else {
        "Nothing to verify, no code changes".to_string()
    };

    let (block, warn) = judge(&found, &verified, staged.as_ref(), strict);
    if !warn.is_empty() {
        println!("Worth knowing ({}):", warn.len());
        for line in warn.iter().take(5) {
            println!("  {line}");
        }
    }
    if block.is_empty() {
        println!("Gate passed. {verified}");
        return Ok(true);
    }

    println!("Blocked, {} problem{}:", block.len(), if block.len() == 1 { "" } else { "s" });
    for line in &block {
        println!("  {line}");
    }
    println!("\nFix it, or hide a flag you've looked at with a line in .agentdashignore. `ai-agentdash verify` runs the tests and records the result.");
    Ok(false)
}

fn hook_path(project: &Path) -> Result<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(["rev-parse", "--git-path", "hooks"])
        .output()
        .context("couldn't run git, is it installed?")?;
    if !out.status.success() {
        bail!("this folder isn't a git repository");
    }
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(project.join(dir).join("pre-commit"))
}

pub fn install(project: &Path) -> Result<()> {
    let hook = hook_path(project)?;
    let exe = std::env::current_exe()?.display().to_string().replace('\\', "/");
    let folder = project.display().to_string().replace('\\', "/");
    let line = format!("\"{exe}\" gate --staged || exit 1");

    if let Ok(existing) = fs::read_to_string(&hook) {
        if !existing.contains(MARKER) {
            bail!("there is already a pre-commit hook at {}. Add this line to it yourself:\n\n  {line}", hook.display());
        }
    }
    let script = format!(
        "#!/bin/sh\n# {MARKER}: stops a commit that includes risky agent work. Remove it with `ai-agentdash gate --uninstall`.\ncd \"{folder}\" || exit 0\n{line}\n"
    );
    if let Some(dir) = hook.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&hook, script)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    println!("Installed {}. Commits that include critical flags or failing checks will be stopped.", hook.display());
    Ok(())
}

pub fn uninstall(project: &Path) -> Result<()> {
    let hook = hook_path(project)?;
    match fs::read_to_string(&hook) {
        Ok(text) if text.contains(MARKER) => {
            fs::remove_file(&hook)?;
            println!("Removed the pre-commit hook.");
        }
        Ok(_) => bail!("the pre-commit hook at {} wasn't installed by ai-agentdash, so it was left alone", hook.display()),
        Err(_) => println!("No pre-commit hook to remove."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(step: usize, severity: Severity, text: &str, paths: &[&str]) -> Found {
        Found { step, severity, text: text.into(), paths: paths.iter().map(|p| p.to_string()).collect() }
    }

    fn staged(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn blocks_critical_flags_on_the_files_being_committed() {
        let all = [
            found(3, Severity::Critical, "Secret written to a file: src/config.ts", &["src/config.ts"]),
            found(5, Severity::Critical, "Force pushed: git push -f", &[]),
            found(6, Severity::High, "Auth check may be gone: src/a.ts", &["src/a.ts"]),
        ];
        let (block, warn) = judge(&all, "Yes: ok", Some(&staged(&["src/config.ts"])), false);

        assert_eq!(block.len(), 1);
        assert!(block[0].starts_with("step 3"));
        assert_eq!(warn.len(), 2);
    }

    #[test]
    fn strict_mode_adds_high_flags_and_unchecked_code() {
        let all = [found(6, Severity::High, "Auth check may be gone", &["src/a.ts"])];

        assert!(judge(&all, "No: no tests or build were run", None, false).0.is_empty());
        assert_eq!(judge(&all, "No: no tests or build were run", None, true).0.len(), 2);
        // "Nothing to verify" must not be mistaken for "No:"
        assert!(judge(&[], "Nothing to verify, no code changes", None, true).0.is_empty());
    }

    #[test]
    fn failing_checks_always_block() {
        let (block, _) = judge(&[], "Failing: `cargo test` failed at step 9", None, false);
        assert_eq!(block.len(), 1);
    }
}
