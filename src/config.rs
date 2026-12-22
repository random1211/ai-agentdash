use std::fs;
use std::path::Path;

use regex::Regex;

/// Settings from `.agentdashrules`, next to the content rules.
#[derive(Default)]
pub struct Config {
    /// `protect | migrations/`: changes here are flagged.
    pub protect: Vec<String>,
    /// `verify | make check`: how to run this project's tests.
    pub verify: Option<String>,
}

pub fn load(root: &Path) -> Config {
    fs::read_to_string(root.join(".agentdashrules")).map(|text| parse(&text)).unwrap_or_default()
}

pub fn parse(text: &str) -> Config {
    let mut config = Config::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        // split once, a test command may contain pipes
        let Some((key, rest)) = line.split_once('|') else {
            continue;
        };
        let value = rest.trim();
        match key.trim() {
            "protect" if !value.is_empty() => config.protect.push(value.to_string()),
            "verify" if !value.is_empty() => config.verify = Some(value.to_string()),
            _ => {}
        }
    }
    config
}

/// Plain text matches anywhere in the path, and `*` matches anything.
pub fn matches(pattern: &str, path: &str) -> bool {
    let path = path.replace('\\', "/").to_lowercase();
    let pattern = pattern.replace('\\', "/").to_lowercase();

    if !pattern.contains('*') {
        return path.contains(pattern.trim_start_matches("./"));
    }
    let parts: Vec<String> = pattern.split('*').map(regex::escape).collect();
    Regex::new(&format!("^{}$", parts.join(".*"))).is_ok_and(|re| re.is_match(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_own_lines() {
        let config = parse("# note\nhigh | Touched billing | stripe\nprotect | migrations/\nverify | make check | tee log.txt\nprotect |\n");

        assert_eq!(config.protect, ["migrations/"]);
        assert_eq!(config.verify.as_deref(), Some("make check | tee log.txt"));
    }

    #[test]
    fn matches_plain_text_and_wildcards() {
        assert!(matches("migrations/", "db/Migrations/001.sql"));
        assert!(matches("src/billing/*", "src/billing/charge.ts"));
        assert!(matches("*.env", "config/prod.env"));
        assert!(!matches("src/billing/*", "src/api/billing.ts"));
        assert!(!matches("migrations/", "src/app.ts"));
    }
}
