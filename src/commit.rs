use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::shadow::Shadow;
use crate::tasks::{self, short};
use crate::{history, receipt, store};

struct Group {
    titles: Vec<String>,
    verified: Vec<String>,
    agents: BTreeSet<String>,
    files: BTreeSet<String>,
    flags: usize,
}

/// Runs git in the project and says whether it succeeded, with its output.
fn git(project: &Path, args: &[&str], input: Option<&str>) -> Result<(bool, String)> {
    let mut command = Command::new("git");
    command.arg("-C").arg(project).args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });

    let mut child = command.spawn().context("couldn't run git, is it installed?")?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(text.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text))
}

/// Puts a task in the group of every earlier task that changed one of its files.
fn add(groups: &mut Vec<Group>, title: String, verified: String, agent: String, files: BTreeSet<String>, flags: usize) {
    let overlapping: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| !g.files.is_disjoint(&files))
        .map(|(i, _)| i)
        .collect();

    let target = match overlapping.first() {
        None => {
            groups.push(Group {
                titles: Vec::new(),
                verified: Vec::new(),
                agents: BTreeSet::new(),
                files: BTreeSet::new(),
                flags: 0,
            });
            groups.len() - 1
        }
        Some(&first) => {
            // later groups that share files fold into the first one, highest index first
            for &i in overlapping.iter().skip(1).rev() {
                let other = groups.remove(i);
                let into = &mut groups[first];
                into.titles.extend(other.titles);
                into.verified.extend(other.verified);
                into.agents.extend(other.agents);
                into.files.extend(other.files);
                into.flags += other.flags;
            }
            first
        }
    };

    let group = &mut groups[target];
    group.titles.push(title);
    group.verified.push(verified);
    group.agents.insert(agent);
    group.files.extend(files);
    group.flags += flags;
}

/// One group per independent task. Tasks that changed the same file go together,
/// because a file's history can't be split after the fact.
fn plan(project: &Path) -> Result<Vec<Group>> {
    let records = store::latest(project)?;
    let shadow = Shadow::open(project);
    let mut groups: Vec<Group> = Vec::new();

    for task in tasks::build(&records).iter().filter(|t| !t.steps.is_empty()) {
        let made = receipt::build(task, shadow.as_ref());
        let files: BTreeSet<String> = made.changed.iter().map(|(_, p)| p.clone()).collect();
        if files.is_empty() {
            continue;
        }
        let agent = task.steps[0].1["event"]["agent"].as_str().unwrap_or("unknown").to_string();

        add(&mut groups, made.title.clone(), made.verified.clone(), agent, files, made.flags.len());
    }
    Ok(groups)
}

fn message(group: &Group) -> String {
    let mut out = short(&group.titles[0], 68);
    if group.titles.len() > 1 {
        out.push_str(&format!(" (+{} related)", group.titles.len() - 1));
    }
    out.push_str("\n\n");
    for (title, verified) in group.titles.iter().zip(&group.verified) {
        out.push_str(&format!("- {title}: {verified}\n"));
    }

    let passed = group.verified.iter().filter(|v| v.starts_with("Yes")).count();
    let verdict = if group.verified.iter().any(|v| v.starts_with("Failing")) {
        "failing"
    } else if passed == group.verified.len() {
        "yes"
    } else if passed > 0 {
        "partly"
    } else {
        "no"
    };
    let agents: Vec<&str> = group.agents.iter().map(String::as_str).collect();
    out.push_str(&format!(
        "\nAgent: {}\nVerified: {verdict}\nFlags: {}\nRecorded-by: ai-agentdash\n",
        agents.join(", "),
        group.flags
    ));
    out
}

pub fn run(project: &Path, yes: bool) -> Result<()> {
    if !git(project, &["rev-parse", "--is-inside-work-tree"], None)?.0 {
        bail!("this folder isn't a git repository, so there is nowhere to commit");
    }
    if !git(project, &["diff", "--cached", "--quiet"], None)?.0 {
        bail!("you already have staged changes, commit or unstage them first so they don't get mixed in");
    }

    let groups = plan(project)?;
    if groups.is_empty() {
        println!("Nothing to commit, the recorded tasks changed no files.");
        return Ok(());
    }

    for (i, group) in groups.iter().enumerate() {
        let n = group.files.len();
        println!("{}. {} ({n} {})", i + 1, short(&group.titles[0], 60), if n == 1 { "file" } else { "files" });
        for file in &group.files {
            println!("     {file}");
        }
        if group.titles.len() > 1 {
            println!("     (combines {} tasks that changed the same files)", group.titles.len());
        }
    }
    println!("\nEach commit stages only its own files, in their current state, and your git hooks run as usual.");
    if !history::confirm(yes)? {
        return Ok(());
    }

    let mut made = 0;
    for group in &groups {
        for file in &group.files {
            // ignored files can't be staged, so they stay out
            if git(project, &["check-ignore", "-q", "--", file.as_str()], None)?.0 {
                continue;
            }
            // a file that never existed in git and is gone again has nothing to stage
            let _ = git(project, &["add", "-A", "--", file.as_str()], None)?;
        }
        if git(project, &["diff", "--cached", "--quiet"], None)?.0 {
            continue;
        }

        let (ok, output) = git(project, &["commit", "-F", "-"], Some(&message(group)))?;
        if !ok {
            bail!("git commit failed after {made} commit(s): {}", output.trim());
        }
        made += 1;
    }

    let count = made.to_string();
    println!("Made {made} commit{}.", if made == 1 { "" } else { "s" });
    if made > 0 {
        let (_, log) = git(project, &["log", "--oneline", "-n", count.as_str()], None)?;
        print!("{log}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(titles: &[&str], verified: &[&str]) -> Group {
        Group {
            titles: titles.iter().map(|t| t.to_string()).collect(),
            verified: verified.iter().map(|v| v.to_string()).collect(),
            agents: BTreeSet::from(["claude".to_string()]),
            files: BTreeSet::new(),
            flags: 1,
        }
    }

    fn files(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn tasks_sharing_a_file_end_up_in_one_commit() {
        let mut groups = Vec::new();
        for (title, names) in [("one", &["a"][..]), ("two", &["b"][..]), ("three", &["a", "b"][..]), ("four", &["c"][..])] {
            add(&mut groups, title.into(), "No: x".into(), "claude".into(), files(names), 0);
        }

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].titles, ["one", "two", "three"]);
        assert_eq!(groups[0].files, files(&["a", "b"]));
        assert_eq!(groups[1].titles, ["four"]);
    }

    #[test]
    fn message_carries_the_evidence_as_trailers() {
        let text = message(&group(&["add coupons"], &["Yes: `npm test` passed after the last edit (step 4)"]));

        assert!(text.starts_with("add coupons\n\n- add coupons: Yes"));
        assert!(text.contains("\nAgent: claude\nVerified: yes\nFlags: 1\nRecorded-by: ai-agentdash\n"));
    }

    #[test]
    fn combined_tasks_are_marked_and_judged_together() {
        let text = message(&group(&["add coupons", "fix rounding"], &["Yes: ok", "No: no tests or build were run"]));

        assert!(text.starts_with("add coupons (+1 related)"));
        assert!(text.contains("Verified: partly"));
    }
}
