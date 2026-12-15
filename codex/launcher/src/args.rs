use crate::read_json;
use std::{fs, path::Path};

const VALUES: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "-i",
    "--image",
    "--local-provider",
    "-m",
    "--model",
    "-p",
    "--profile",
    "-s",
    "--sandbox",
    "-C",
    "--cd",
    "--add-dir",
    "-a",
    "--ask-for-approval",
    "--remote-auth-token-env",
];
const COMMANDS: &[&str] = &[
    "agents",
    "exec",
    "e",
    "review",
    "login",
    "logout",
    "mcp",
    "plugin",
    "app-server",
    "remote-control",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "apply",
    "a",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "unarchive",
    "cloud",
    "exec-server",
    "features",
    "help",
];

pub struct Mode {
    pub interactive: bool,
    pub history: bool,
    pub auto: bool,
    model: bool,
    tier: bool,
}

impl Mode {
    pub fn parse(args: &[&str]) -> Self {
        let external = args.iter().take_while(|a| **a != "--").any(|arg| {
            matches!(
                *arg,
                "-h" | "--help"
                    | "-V"
                    | "--version"
                    | "--remote"
                    | "--oss"
                    | "--worktree"
                    | "--cloud"
            ) || arg.starts_with("--remote=")
        });
        let exec = matches!(args.first(), Some(&"exec" | &"e"));
        let mut model = true;
        let mut tier = true;
        let mut flags = args[usize::from(exec)..].iter().copied();
        let mut first = "";
        while let Some(arg) = flags.next() {
            if arg == "--" {
                break;
            }
            if !arg.starts_with('-') {
                first = arg;
                break;
            }
            let value = VALUES.contains(&arg).then(|| flags.next()).flatten();
            if arg.starts_with("-m")
                || arg.starts_with("-p")
                || matches!(arg.split('=').next(), Some("--model" | "--profile"))
            {
                model = false;
            }
            let config = match arg {
                "-c" | "--config" => value,
                _ => arg
                    .strip_prefix("--config=")
                    .or_else(|| arg.strip_prefix("-c")),
            };
            match config
                .and_then(|s| s.split_once('='))
                .map(|(k, _)| k.trim())
            {
                Some("model" | "model_reasoning_effort") => model = false,
                Some("service_tier") => tier = false,
                _ => {}
            }
        }
        let command = if exec { "exec" } else { first };
        let interactive = !external && !COMMANDS.contains(&command);
        let auto = interactive || (!external && matches!(command, "exec" | "e" | "review"));
        let history = auto || (!external && matches!(command, "archive" | "delete" | "unarchive"));
        let new_session = (interactive || exec) && !matches!(first, "resume" | "fork");
        Self {
            interactive,
            auto,
            history,
            model: model && new_session,
            tier: tier && new_session,
        }
    }

    pub fn defaults(&self, dir: &Path, home: &Path) -> Vec<String> {
        let mut args = Vec::new();
        if !self.model && !self.tier {
            return args;
        }
        let settings = fs::read_to_string(dir.join("defaults.toml"))
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let setting = |key: &str| settings.get(key).and_then(toml::Value::as_str);
        let mut set = |key: &str, value: &str| {
            args.extend([
                "-c".into(),
                format!("{key}={}", serde_json::Value::from(value)),
            ])
        };
        if self.model {
            let fallback = setting("model").unwrap_or("gpt-6.2-sol");
            let catalog = read_json(&home.join("models_cache.json"));
            set("model", latest_sol(&catalog, fallback));
            set(
                "model_reasoning_effort",
                setting("model_reasoning_effort").unwrap_or("high"),
            );
        }
        if self.tier {
            set(
                "service_tier",
                match setting("service_tier") {
                    None | Some("fast") => "priority",
                    Some(tier) => tier,
                },
            );
        }
        args
    }
}

fn latest_sol<'a>(catalog: &'a serde_json::Value, fallback: &'a str) -> &'a str {
    fn version(slug: &str) -> Option<Vec<u32>> {
        let mut parts = slug
            .strip_prefix("gpt-")?
            .strip_suffix("-sol")?
            .split('.')
            .map(str::parse)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(parts)
    }
    let Some(mut current) = version(fallback) else {
        return fallback;
    };
    let mut best = fallback;
    for model in catalog["models"].as_array().into_iter().flatten() {
        if model["visibility"] == "list"
            && model["supported_in_api"] != false
            && let Some(slug) = model["slug"].as_str()
            && let Some(candidate) = version(slug)
            && candidate > current
        {
            best = slug;
            current = candidate;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_sessions_keep_defaults() {
        for args in [
            &["resume", "--last"][..],
            &["-C", "/work", "fork"],
            &["exec", "resume"],
        ] {
            let mode = Mode::parse(args);
            assert!(mode.history && !mode.model && !mode.tier);
        }
    }

    #[test]
    fn user_overrides_win_independently() {
        let mode = Mode::parse(&["-C", "resume", "-c", "model = 'custom'"]);
        assert!(mode.interactive && !mode.model && mode.tier);
        let mode = Mode::parse(&["exec", "--config=service_tier='flex'", "prompt"]);
        assert!(!mode.interactive && mode.model && !mode.tier);
        assert!(!Mode::parse(&["-psaved"]).model);
    }

    #[test]
    fn local_history_scope() {
        for command in ["login", "app-server", "--remote=host", "--help", "--oss"] {
            let mode = Mode::parse(&[command]);
            assert!(!mode.auto && !mode.history);
        }
        assert!(Mode::parse(&["--", "--help"]).interactive);
        let archive = Mode::parse(&["archive"]);
        assert!(archive.history && !archive.auto);
    }

    #[test]
    fn newest_visible_sol_uses_numeric_versions() {
        let models = json!({"models":[
            {"slug":"gpt-6.10-sol","visibility":"list"},
            {"slug":"gpt-7-sol","visibility":"hidden"},
            {"slug":"gpt-8-sol","visibility":"list","supported_in_api":false}
        ]});
        assert_eq!(latest_sol(&models, "gpt-6.9-sol"), "gpt-6.10-sol");
        assert_eq!(latest_sol(&models, "custom"), "custom");
    }
}
