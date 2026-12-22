use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::init::{self, Agent};
use crate::shadow::Shadow;
use crate::tasks::{self, short};
use crate::{history, store, team};

/// Copies the project as it was at one point into a new folder, ready for another agent.
pub fn run(project: &Path, step: Option<usize>, task: Option<usize>, to: &Path) -> Result<()> {
    let shadow = Shadow::open(project)
        .context("no snapshots here, run `ai-agentdash init` first (needs git)")?;
    let records = store::latest(project)?;
    let all = tasks::build(&records);

    let (snapshot, prompt, label) = match (task, step) {
        (Some(n), _) => {
            let found = all.get(n.wrapping_sub(1)).with_context(|| format!("there is no task {n}"))?;
            let base = found.base.with_context(|| format!("task {n} has no snapshot to start from"))?;
            (base.to_string(), found.prompt.clone(), format!("before task {n}"))
        }
        (None, Some(s)) => {
            let (before, _) = history::at(&records, s)?;
            let prompt = all
                .iter()
                .find(|t| t.steps.iter().any(|(n, _)| *n == s))
                .and_then(|t| t.prompt.clone());
            (before.to_string(), prompt, format!("before step {s}"))
        }
        (None, None) => bail!("say where to fork from, like `ai-agentdash fork 7 --to ../try-2` or `fork --task 2 --to ../try-2`"),
    };

    let dest = team::clean(&project.join(to));
    if dest.starts_with(team::clean(project)) {
        bail!("put the fork outside this project, like ../try-2, or it would be recorded as part of it");
    }
    if dest.exists() && fs::read_dir(&dest)?.next().is_some() {
        bail!("{} already has files in it", dest.display());
    }

    shadow.export(&snapshot, &dest)?;

    let meta = dest.join(".agentdash");
    fs::create_dir_all(&meta)?;
    let note = json!({
        "from": project.display().to_string(),
        "point": label,
        "prompt": prompt,
        "snapshot": snapshot,
    });
    fs::write(meta.join("fork.json"), serde_json::to_string_pretty(&note)? + "\n")?;

    init::run(&dest, Agent::All)?;

    println!("\nForked the project as it was {label} into {}.", dest.display());
    println!("Files git ignores (node_modules, .env) weren't copied, so reinstall dependencies there.");
    match prompt {
        Some(text) => println!("Run an agent in that folder with the same request:\n\n  {}\n", short(&text.replace('\n', " "), 600)),
        None => println!("No request text was recorded for this point, so give the agent the task yourself."),
    }
    println!("When it's done: ai-agentdash compare . {}", to.display());
    Ok(())
}
