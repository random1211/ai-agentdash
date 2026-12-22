use serde_json::Value;

// with no prompt hook, a long quiet stretch is the best sign of a new request
const IDLE_MS: u64 = 10 * 60 * 1000;

pub struct Task<'a> {
    pub number: usize,
    pub prompt: Option<String>,
    /// Snapshot from just before the task started.
    pub base: Option<&'a str>,
    /// (step number, record), numbered like `steps` and the report.
    pub steps: Vec<(usize, &'a Value)>,
}

impl Task<'_> {
    pub fn title(&self) -> String {
        match self.prompt.as_deref().and_then(|p| p.lines().find(|l| !l.trim().is_empty())) {
            Some(line) => short(line.trim(), 70),
            None => format!("Session part {}", self.number),
        }
    }
}

pub fn short(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{cut}...")
}

pub fn build(records: &[Value]) -> Vec<Task<'_>> {
    let mut tasks: Vec<Task> = Vec::new();
    let mut step_number = 0;
    let mut last_time: Option<u64> = None;

    for record in records {
        let event = &record["event"];
        let time = record["time"].as_u64();

        match event["hook_event_name"].as_str().unwrap_or("") {
            "UserPromptSubmit" => tasks.push(Task {
                number: tasks.len() + 1,
                prompt: event["prompt"].as_str().map(str::to_string),
                base: record["after"].as_str(),
                steps: Vec::new(),
            }),
            "PostToolUse" | "PostToolUseFailure" => {
                step_number += 1;
                let idle = matches!((last_time, time), (Some(a), Some(b)) if b.saturating_sub(a) > IDLE_MS);
                // a check run afterwards belongs to the work it checks, however long ago that was
                let late_check = record["independent"] == true;
                let split = tasks.last().is_none_or(|t| t.prompt.is_none() && idle && !late_check);
                if split {
                    tasks.push(Task {
                        number: tasks.len() + 1,
                        prompt: None,
                        base: record["before"].as_str(),
                        steps: Vec::new(),
                    });
                }
                if let Some(task) = tasks.last_mut() {
                    task.steps.push((step_number, record));
                }
            }
            _ => {}
        }
        if time.is_some() {
            last_time = time;
        }
    }
    tasks
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_steps_under_prompts() {
        let step = |t: u64| json!({ "time": t, "event": { "hook_event_name": "PostToolUse" } });
        let prompt = |t: u64, text: &str| {
            json!({ "time": t, "after": "abc", "event": { "hook_event_name": "UserPromptSubmit", "prompt": text } })
        };
        let records = [prompt(1, "add login\nplease"), step(2), step(3), prompt(4, "fix typo"), step(5)];

        let tasks = build(&records);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].title(), "add login");
        assert_eq!(tasks[0].steps.len(), 2);
        assert_eq!(tasks[1].steps[0].0, 3);
        assert_eq!(tasks[0].base, Some("abc"));
    }

    #[test]
    fn long_pause_without_prompts_starts_a_new_part() {
        let step = |t: u64| json!({ "time": t, "event": { "hook_event_name": "PostToolUse" } });
        let tasks = build(&[step(1), step(2), step(2 + 11 * 60 * 1000)]);

        assert_eq!(tasks.len(), 2);
    }
}
