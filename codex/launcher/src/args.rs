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
    pub profile: bool,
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
        let profile = args.iter().take_while(|a| **a != "--").any(|arg| {
            arg.starts_with("-p") || *arg == "--profile" || arg.starts_with("--profile=")
        });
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
            if arg.starts_with("-m") || arg == "--model" || arg.starts_with("--model=") {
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
            profile,
            model: model && new_session && !profile,
            tier: tier && new_session && !profile,
        }
    }

    pub fn defaults(&self, dir: &Path, home: &Path) -> Vec<String> {
        let mut args = Vec::new();
        if !self.model && !self.tier {
            return args;
        }
        // Account homes point at one live config. Use packaged values only
        // as fallbacks, so a model or tier changed in the TUI stays selected.
        let read = |path| {
            fs::read_to_string(path)
                .ok()
                .and_then(|s| s.parse::<toml::Table>().ok())
                .unwrap_or_default()
        };
        let defaults = read(dir.join("defaults.toml"));
        let settings = read(home.join("config.toml"));
        let setting = |key: &str| {
            settings
                .get(key)
                .or_else(|| defaults.get(key))
                .and_then(toml::Value::as_str)
        };
        let mut set =
            |key: &str, value: &str| args.push(format!("{key}={}", serde_json::Value::from(value)));
        if self.model {
            let fallback = setting("model").unwrap_or("gpt-6.3-astra");
            let effort = setting("model_reasoning_effort").unwrap_or("medium");
            if settings.get("model").is_some() && settings.get("model") != defaults.get("model") {
                set("model", fallback);
            } else {
                let catalog = read_json(&home.join("models_cache.json"));
                set("model", latest_astra(&catalog, fallback, effort));
            }
            set("model_reasoning_effort", effort);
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

fn latest_astra<'a>(catalog: &'a serde_json::Value, fallback: &'a str, effort: &str) -> &'a str {
    fn version(slug: &str) -> Option<Vec<u32>> {
        let mut parts = slug
            .strip_prefix("gpt-")?
            .strip_suffix("-astra")?
            .split('.')
            .map(str::parse)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(parts)
    }
    if version(fallback).is_none() {
        return fallback;
    }
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| {
            model["visibility"] == "list"
                && model["supported_in_api"] != false
                && model["supported_reasoning_levels"]
                    .as_array()
                    .is_none_or(|levels| levels.iter().any(|level| level["effort"] == effort))
        })
        .filter_map(|model| {
            let slug = model["slug"].as_str()?;
            Some((version(slug)?, slug))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map_or(fallback, |(_, slug)| slug)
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
        for args in [
            &["-psaved"][..],
            &["--profile", "saved"],
            &["--profile=saved"],
        ] {
            let mode = Mode::parse(args);
            assert!(mode.profile && !mode.model && !mode.tier);
        }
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
    fn newest_compatible_astra_uses_numeric_versions() {
        let models = json!({"models":[
            {"slug":"gpt-6.10-astra","visibility":"list","supported_reasoning_levels":[{"effort":"medium"}]},
            {"slug":"gpt-6.9-astra","visibility":"list"},
            {"slug":"gpt-7-astra","visibility":"hidden"},
            {"slug":"gpt-8-astra","visibility":"list","supported_in_api":false},
            {"slug":"gpt-9-astra","visibility":"list","supported_reasoning_levels":[{"effort":"low"}]},
            {"slug":"gpt-10-sol","visibility":"list"}
        ]});
        assert_eq!(
            latest_astra(&models, "gpt-6.3-astra", "medium"),
            "gpt-6.10-astra"
        );
        assert_eq!(latest_astra(&models, "custom", "medium"), "custom");
        assert_eq!(
            latest_astra(&json!({}), "gpt-6.3-astra", "medium"),
            "gpt-6.3-astra"
        );
    }

    #[test]
    fn new_sessions_default_to_astra_medium() {
        let dir = tempfile::tempdir().unwrap();
        for args in [&[][..], &["exec", "prompt"]] {
            assert_eq!(
                Mode::parse(args).defaults(dir.path(), dir.path()),
                [
                    r#"model="gpt-6.3-astra""#,
                    r#"model_reasoning_effort="medium""#,
                    r#"service_tier="priority""#,
                ]
            );
        }
    }
    #[test]
    fn live_settings_override_packaged_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("defaults.toml"), "model = 'gpt-6.3-astra'").unwrap();
        fs::write(
            dir.join("config.toml"),
            "model = 'gpt-6.1-astra'\nmodel_reasoning_effort = 'high'\nservice_tier = 'default'",
        )
        .unwrap();
        fs::write(
            dir.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-6.9-astra","visibility":"list"}]}"#,
        )
        .unwrap();
        assert_eq!(
            Mode::parse(&[]).defaults(dir, dir),
            [
                r#"model="gpt-6.1-astra""#,
                r#"model_reasoning_effort="high""#,
                r#"service_tier="default""#,
            ]
        );
        assert!(Mode::parse(&["resume"]).defaults(dir, dir).is_empty());
    }
}
