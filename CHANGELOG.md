# Changelog

## 0.6.1

Bug fixes.

- Failing tests could be missed when an agent returned output as structured data, or when the summary came after 20,000 characters
- After `undo` or `rewind`, the undo log could be mistaken for the latest session
- A patch touching several files credited only the first one
- Files written by a `verify` run were counted as the agent's work, so `commit` could include them
- `gate --verify` now blocks when the tests fail or can't run
- `rewind` prints how to undo it before it changes anything
- Patch paths from a subfolder now point at the right files
- `verify` runs are no longer flagged or counted as the agent repeating itself
- Fewer false flags for Claude's own notes and temporary files
- Snapshots leave out hook files and cache folders, and ignore your git hooks
- `steps` works without git

## 0.6.0

- `verify`: run the project's tests and record the result, so "verified" doesn't depend on the agent
- `gate`: stop on critical flags and failing checks, with an optional git pre-commit hook
- `protect | path` and `verify | command` in `.agentdashrules`
- A check you ran yourself is never split off into a new task

## 0.5.0

- Renamed to ai-agentdash (the old agent-blackbox name was used by several other projects). `scripts/rename.js` renames it again in one command.
- `commit`: git commits from a session, one per task, with the agent, verification and flag count as trailers
- `review`: changed files ranked by how carefully to read them
- `handoff`: a briefing built from recorded facts, optionally handed to Claude Code at every session start
- `fork` and `compare`: copy the project as it was at a step or task and compare two attempts by evidence
- `scorecard`: per-agent verified rate, flags, stuck loops and times undone
- `undo` and `rewind` now note which agent's work was put back
- The data folder is now `.agentdash/`. Running `init` again replaces hooks written under the old name.

## 0.4.2

- `team`, `rewind --agent`, `--also` for several worktrees, `receipt --all`, collision warnings
- `rm` is only flagged where a command runs, so `grep 'rm -rf' docs` no longer trips it
- Test runs are only recognised at the start of a command

## 0.4.1

- Tasks, receipts, `rewind --task`, `live` and `alerts`
