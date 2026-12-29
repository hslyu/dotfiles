use crate::read_json;
use std::{fs, path::Path};

// Keep related flags and their short forms together.
#[rustfmt::skip]
const VALUES: &[&str] = &[
    "-c", "--config", "--enable", "--disable",
    "-m", "--model", "-p", "--profile", "--local-provider",
    "-s", "--sandbox", "-a", "--ask-for-approval", "--remote-auth-token-env",
    "-i", "--image", "-C", "--cd", "--add-dir",
];

#[rustfmt::skip]
const COMMANDS: &[&str] = &[
    "agents", "exec", "e", "review", "apply", "a", "queue",
    "archive", "unarchive", "delete", "migrate-rollouts",
    "login", "logout", "mcp", "plugin", "features",
    "app-server", "exec-server", "remote-control", "cloud",
    "completion", "update", "doctor", "sandbox", "debug", "help",
];

/// Options consumed by the launcher precede the arguments forwarded to Codex.
#[derive(Debug, PartialEq)]
pub(crate) enum Route<'a> {
    Accounts(&'a [&'a str]),
    Chats(&'a [&'a str]),
    Codex { account: Option<&'a str>, apps: Vec<&'a str>, args: &'a [&'a str] },
}

pub(crate) fn route<'a>(
    shortcut: Option<&'a str>,
    args: &'a [&'a str],
) -> anyhow::Result<Route<'a>> {
    use anyhow::{bail, ensure};
    const APP_USAGE: &str = "Usage: codex --with-app APP[,APP...] [COMMAND]";
    ensure!(
        shortcut.is_none()
            || !args.first().is_some_and(|s| *s == "--account" || s.starts_with("--account=")),
        "Use codex --account to choose a different login."
    );
    let mut required = Vec::new();
    let (account, args) = match args {
        ["--with-app", apps, rest @ ..] => {
            ensure!(shortcut.is_none(), "Use codex --with-app without an account shortcut.");
            required = apps.split(',').map(str::trim).collect();
            ensure!(required.iter().all(|s| !s.is_empty() && !s.starts_with('-')), APP_USAGE);
            (Some("auto"), rest)
        }
        ["--with-app"] => bail!(APP_USAGE),
        ["accounts", rest @ ..] => return Ok(Route::Accounts(rest)),
        ["chats", rest @ ..] => return Ok(Route::Chats(rest)),
        ["--account", account, rest @ ..] => (Some(*account), rest),
        ["--account"] => bail!("Usage: codex --account EMAIL[:PLAN] [COMMAND]"),
        [first, rest @ ..] if first.starts_with("--account=") => (Some(&first[10..]), rest),
        args => (shortcut, args),
    };
    Ok(Route::Codex { account, apps: required, args })
}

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
        const EXTERNAL: &[&str] =
            &["-h", "--help", "-V", "--version", "--remote", "--oss", "--worktree", "--cloud"];
        let mut profile = false;
        let mut external = false;
        for &arg in args.iter().take_while(|&&arg| arg != "--") {
            external |= EXTERNAL.contains(&arg) || arg.starts_with("--remote=");
            profile |= arg.starts_with("-p") || arg == "--profile" || arg.starts_with("--profile=");
        }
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
            let value = if VALUES.contains(&arg) { flags.next() } else { None };
            if arg.starts_with("-m") || arg == "--model" || arg.starts_with("--model=") {
                model = false;
            }
            let config = match arg {
                "-c" | "--config" => value,
                _ => arg.strip_prefix("--config=").or_else(|| arg.strip_prefix("-c")),
            };
            match config.and_then(|s| s.split_once('=')).map(|(k, _)| k.trim()) {
                Some("model" | "model_reasoning_effort") => model = false,
                Some("service_tier") => tier = false,
                _ => {}
            }
        }
        let command = if exec { "exec" } else { first };
        let interactive = !external && !COMMANDS.contains(&command);
        let auto = interactive || (!external && matches!(command, "exec" | "e" | "review"));
        let history = auto || (!external && matches!(command, "archive" | "delete" | "unarchive"));
        let new_session = !profile && (interactive || exec) && !matches!(first, "resume" | "fork");
        Self {
            interactive,
            auto,
            history,
            profile,
            model: model && new_session,
            tier: tier && new_session,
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
            settings.get(key).or_else(|| defaults.get(key)).and_then(toml::Value::as_str)
        };
        let mut set =
            |key: &str, value: &str| args.push(format!("{key}={}", serde_json::Value::from(value)));
        if self.model {
            let fallback = setting("model").unwrap_or("gpt-6.3-astra");
            let effort = setting("model_reasoning_effort").unwrap_or("medium");
            if settings.contains_key("model") && settings.get("model") != defaults.get("model") {
                set("model", fallback);
            } else {
                let catalog = read_json(&home.join("models_cache.json"));
                set("model", latest_astra(&catalog, fallback, effort));
            }
            set("model_reasoning_effort", effort);
        }
        if self.tier {
            let tier = match setting("service_tier") {
                None | Some("fast") => "priority",
                Some(tier) => tier,
            };
            set("service_tier", tier);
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
