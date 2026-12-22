# ai-agentdash

Run several coding agents like a team. Turn their work into clean commits, know which files to read first, hand work from one agent to the next and see which agent you can trust.

![An example session: commit, review, scorecard and compare](docs/demo.svg)

Everything runs on your machine. No account, no server, no model calls.

## What it does that I couldn't find elsewhere

I searched for tools doing each of these in December 2026. If you know one I missed, please open an issue.

**1. Commits, one per task, with the evidence in the message.** `commit` turns the latest session into git commits: one per request you gave the agent, each carrying the agent name, whether a test passed after its last edit and its flag count as git trailers. Tasks that changed the same file are combined, since a file's history can't be split after the fact. I found tools that write commit messages with a model, but none that split a recorded session into commits.

**2. A reading order for the diff.** `review` ranks the changed files by how carefully a person should read them: serious flags, config and auth files, changes made after the last passing test run, churn, size and files with no test change. You get "read carefully", "worth a look" and "low risk" lists, with the reason for each. It is a reading order, not a verdict on the code.

**3. A handoff built from what ran.** `handoff` writes a briefing for the next session: what is done and verified, what is not verified, what is failing, open flags and the commands the agent kept retrying. Other handoff tools ask the model to summarise itself. This one is built from tool calls, test results and file snapshots. With `handoff --auto on`, Claude Code gets it at the start of every session, including after `/compact`, and it is saved to `.agentdash/handoff.md` for other agents to read.

**4. Race two agents on the same task.** `fork` copies the project as it was before any step or task into a new folder, with recording already on, and prints the original request. Run a different agent there, then `compare . ../try-2` puts both attempts side by side: steps, time, files changed, verification, flags, which files differ, and a suggested winner with the reasons. Forking exists in several editors and apps, mostly for conversations. This works on project files, with any agent, and compares by evidence.

**5. A scorecard from your own sessions.** `scorecard` shows, per agent, how often its tasks were verified, how many serious flags per task, how often it got stuck, and how many times you had to undo its work. Small samples are marked.

## What it is built on

All of this needs a recorder, so it is included. Other tools record and undo too. What is specific here:

- Snapshots of your files, taken after every agent action, so changes made by scripts and shell commands are caught, not just edits.
- **Receipts** for every task: files changed, and whether a test or build passed after the last edit.
- 23 rules for risky commands (tested against more than 50 labelled cases), plus leaked secrets, `.env` access, files outside the project, new packages, skipped or deleted tests and removed auth checks.
- `rewind` and `undo` that preview first and can themselves be undone. `rewind --agent codex` puts back only that agent's files and skips anything another agent changed afterwards.
- `team`, which shows which agent changed which file and where two collided, across several worktrees.
- A `live` page with a card per agent, and optional desktop `alerts`.

## Keeping agent work in check

- **`verify`** runs your project's tests and records the result as a step in the latest session. Receipts, `commit` and `compare` then count it, even if the agent never ran a test. It finds the command itself for npm, pnpm, yarn, cargo, go, pytest and `make test`. For anything else, add `verify | make check` to `.agentdashrules`. A command from that file is shown and needs your OK once, because a cloned repo could plant one. It exits with the test run's result, so it works in scripts.
- **`gate`** stops when the latest session has critical flags or failing checks, and with `--strict` also high flags and code changed without a passing check. `gate --install` adds a git pre-commit hook that runs `gate --staged`: it only counts problems about the files you are committing, and ignores a session more than a day old, so it won't block your own unrelated commits. `gate --verify` runs the tests first.
- **`protect | migrations/`** in `.agentdashrules` flags any change to that path as high. Plain text matches anywhere in the path and `*` matches anything, like `protect | src/billing/*`.

## Try it

```
npx @random1211/ai-agentdash demo
```

This opens a sample report. Nothing in your project is touched.

## Install

You need [Node.js](https://nodejs.org) 18 or newer, and **git for snapshots, rewind, fork and commit**.

```
cd your-project
npx @random1211/ai-agentdash init
```

Then use your agent as usual. To type just `ai-agentdash`, install it once with `npm i -g @random1211/ai-agentdash`. With Rust: `cargo install --git https://github.com/random1211/ai-agentdash`.

Already used Claude Code in a project? `npx @random1211/ai-agentdash scan` checks your past sessions before you install anything.

## Commands

| Command | What it does |
|---|---|
| `commit` | Git commits from the latest session, one per task, with evidence trailers |
| `review` | Changed files ranked by how carefully to read them |
| `handoff` | Briefing for the next session. `--auto on` hands it to Claude Code automatically |
| `fork 7 --to ../try-2` | Copy the project as it was before step 7 (or `--task 2`) into a new folder |
| `compare . ../try-2` | Two attempts side by side. Add `:3` to a folder to pick one task |
| `scorecard` | Per-agent record from your own sessions. `--also ../other` adds folders |
| `verify` | Runs your tests now and records the result as a step, so "verified" doesn't depend on the agent |
| `gate` | Exits with an error on critical flags or failing checks. `--strict`, `--staged`, `--verify`, `--install` |
| `init` | Sets up hooks. `--agent claude`, `codex`, `cursor`, `copilot` or `opencode` for just one |
| `scan` | Checks past Claude Code sessions in this folder |
| `receipt` | What the agent did for a task. `--pr` for pull request text, `--all` for every agent |
| `check`, `report`, `sessions` | Flags in the terminal, a timeline with diffs, and a list of sessions |
| `steps`, `diff 7` | Tasks and steps with the files each changed, and one step's changes |
| `undo 7 --file f`, `rewind 7` | Put back one file or the whole project. `--task 2` and `--agent codex` also work |
| `team`, `live` | Who changed what and where agents collided, and a live page of every agent |
| `alerts on` | Notification for critical flags, stuck agents and collisions (macOS and Linux) |

Run each one as `npx @random1211/ai-agentdash <command>`. Hide a flag by adding part of its text to `.agentdashignore`. Add your own rules in `.agentdashrules` as `level | title | regex`.

## Works with

Claude Code, Codex, Cursor, Copilot CLI and OpenCode. Codex asks you to trust the hook with `/hooks`. Copilot CLI reads the Claude settings file. The hook files hold a path from your machine, so don't commit them. Cursor and OpenCode don't send your prompts, so there a long pause starts a new task instead.

## Privacy

Everything stays on your machine, in `.agentdash/`. Secrets matching known patterns are masked in the logs. Snapshots are plain copies of your files, except `.env`, `node_modules`, common cache folders and anything git ignores. Prompts are saved with secrets masked.

## Limits

- Detection is pattern matching. It reads wrapped commands, base64 and scripts the agent runs directly, but heavier obfuscation can slip past.
- "Verified" only says a test or build command passed after the last edit. It does not say the tests cover the change.
- `commit` stages each file as it is now, so if you edited a file yourself afterwards, your edits go in too. It never touches files outside its tasks.
- `review` and the `compare` suggestion are heuristics from the log. Read the files.
- `fork` copies files only, not git history, and not files git ignores.
- `handoff --auto` reaches Claude Code only. Other agents can be told to read `.agentdash/handoff.md`.
- Shell commands run while another agent is active can only be credited when they name the file. Agents on other machines can't be seen.
- `gate` reads your local logs, so it is a local safeguard. A hook can be skipped with `git commit --no-verify`, and CI machines have no logs to check.
- `verify` guesses the test command for common projects. If it guesses wrong, set it with `verify | ...`.
- Rewind can't undo database changes, pushes or anything outside the project.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). MIT license.

---

Developed with agentic tooling and maintained in the open.
