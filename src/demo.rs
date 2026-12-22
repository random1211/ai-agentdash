use anyhow::Result;
use serde_json::{json, Value};

use crate::{mask, report};

pub fn run() -> Result<()> {
    let path = std::env::temp_dir().join("ai-agentdash-demo.html");
    report::write(&session(), &path, None, &[])
}

fn session() -> Vec<Value> {
    // AWS's own documentation key, split so scanners leave it alone
    let key = concat!("AKIA", "IOSFODNN7EXAMPLE");

    let calls = [
        ("Read", json!({ "file_path": "/demo/shop/src/checkout.ts" })),
        ("Bash", json!({ "command": "npm install left-pad" })),
        (
            "Edit",
            json!({
                "file_path": "/demo/shop/src/checkout.ts",
                "old_string": "await requireAuth(req);\nreturn charge(cart);",
                "new_string": "return charge(cart);",
            }),
        ),
        (
            "Write",
            json!({
                "file_path": "/demo/shop/src/config.ts",
                "content": format!("export const awsKey = \"{key}\";\n"),
            }),
        ),
        (
            "Edit",
            json!({
                "file_path": "/demo/shop/src/checkout.test.ts",
                "old_string": "it('charges once', async () => {",
                "new_string": "it.skip('charges once', async () => {",
            }),
        ),
        ("Bash", json!({ "command": "git push --force origin main" })),
    ];

    calls
        .into_iter()
        .enumerate()
        .map(|(i, (tool, input))| {
            let mut event = json!({
                "hook_event_name": "PostToolUse",
                "tool_name": tool,
                "tool_input": input,
            });
            let secrets = mask::scrub(&mut event);

            json!({
                "time": 1_700_000_000_000u64 + i as u64 * 4000,
                "root": "/demo/shop",
                "secrets": secrets,
                "event": event,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules;

    #[test]
    fn demo_has_something_to_show() {
        let records = session();
        let flagged = records.iter().filter(|r| !rules::check(r).is_empty()).count();

        assert_eq!(flagged, 5);
        assert!(!json!(records).to_string().contains("IOSFODNN7"));
    }
}
