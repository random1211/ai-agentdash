# Contributing

Run `cargo test` before opening a pull request. Rewind and the snapshot tests need git installed.

Rules live in `src/rules/`. A new one needs a test for what it catches and one for what it should ignore.

Good places to start:

- Go and PHP skipped tests
- Package installs through `uv` and `poetry`
- Open database rules (Firebase, Supabase)

Run `node scripts/rename.js new-name` to rename the project everywhere.

Never paste real keys into issues, tests or logs.
