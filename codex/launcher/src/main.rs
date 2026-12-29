mod accounts;
mod args;
mod runtime;
mod server;
mod startup;

use anyhow::{Result, ensure};
use args::Mode;
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

struct Launcher {
    home: PathBuf,
    root: PathBuf,
    cache: PathBuf,
    dir: PathBuf,
    package: PathBuf,
    native: PathBuf,
    version: String,
}

fn terminal() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key).filter(|p| !p.is_empty()).map(PathBuf::from)
}

fn read_json(path: &Path) -> Value {
    fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn set_home(cmd: &mut Command, home: &Path) {
    cmd.env("CODEX_HOME", home)
        .env_remove("CODEX_INLINE_SELECT")
        .env_remove("CODEX_SQLITE_HOME")
        .env_remove("CODEX_INLINE_HISTORY_HOME");
}

fn configure_balance(cmd: &mut Command, automatic: bool, resumed: bool) {
    cmd.env_remove("CODEX_INLINE_REBALANCE_TO").env_remove("CODEX_INLINE_BALANCE");
    if (automatic || resumed) && env::var("CODEX_ACCOUNT_BALANCE").as_deref() != Ok("0") {
        cmd.env("CODEX_INLINE_BALANCE", if resumed { "resumed" } else { "1" });
    }
}

impl Launcher {
    fn set_history_home(&self, cmd: &mut Command) -> Result<()> {
        let root = self.root.canonicalize()?;
        cmd.env("CODEX_SQLITE_HOME", &root).env("CODEX_INLINE_HISTORY_HOME", &root);
        Ok(())
    }

    async fn run(&self) -> Result<()> {
        let mut argv = env::args_os();
        let program = argv.next().unwrap_or_default();
        let shortcut = Path::new(&program)
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("codex-"))
            .filter(|s| *s != "launcher");
        let mut raw: Vec<_> = argv.collect();
        let shared = self.root.join(".shared-history").is_file();
        if raw.first().is_some_and(|s| s == "chats")
            && (raw.len() == 1 || (raw.len() == 2 && raw[1] == "--last"))
        {
            raw[0] = "resume".into();
        }
        let args: Vec<_> = raw.iter().map(|s| s.to_str().unwrap_or_default()).collect();
        let (mut name, required, args) = match args::route(shortcut, &args)? {
            args::Route::Accounts(rest) => return self.accounts(rest).await,
            args::Route::Chats(rest) => return self.chats(rest, shared).await,
            args::Route::Codex { account, apps, args } => (account, apps, args),
        };
        let mode = Mode::parse(args);
        // Profiles may have been created since the last accounts link.
        if mode.profile {
            for (_, home) in self.homes()? {
                self.share_settings(&home)?;
            }
        }
        let inherited = env_path("CODEX_HOME");
        let interactive = mode.interactive && terminal();
        if name.is_none() && shared && mode.interactive && inherited.is_none() {
            if interactive && let Some(preview) = self.preview() {
                let mut cmd = self.command(true, true).await?;
                if Path::new(cmd.get_program()).with_file_name("deferred-account").is_file() {
                    cmd.args(&raw);
                    return self.start(cmd, &mode, &preview).await;
                }
            }
            name = Some("auto");
        }
        let account = match name {
            Some("auto") => {
                ensure!(shared, "Enable shared history with codex accounts import.");
                ensure!(mode.auto, "Choose a named account for this command.");
                let (dir, label) = self.best_account(&required).await?;
                eprintln!("[codex] Account: {label}");
                dir
            }
            Some(selector) => self.select(selector, args).await?,
            None => inherited.unwrap_or_else(|| self.root.clone()),
        };
        let account = std::path::absolute(account)?;
        let history = shared
            && mode.history
            && (name.is_some() || account == self.root || self.is_managed(&account)?);
        let mut cmd = self.command(history, interactive).await?;
        let resumed = name.is_some()
            && name == env::var("CODEX_INLINE_REBALANCE_TO").ok().as_deref()
            && args.first() == Some(&"resume");
        if history
            && mode.interactive
            && name.is_some()
            && matches!(args, ["resume", "--no-daemon", _])
            && env_path("CODEX_INLINE_LAUNCHER").is_some()
            && env_path("CODEX_HOME").and_then(|home| home.canonicalize().ok())
                != account.canonicalize().ok()
        {
            self.refresh_in_background();
        }
        configure_balance(
            &mut cmd,
            history && mode.interactive && name == Some("auto") && required.is_empty(),
            resumed && history,
        );
        if name.is_some() {
            set_home(&mut cmd, &account);
        }
        if history {
            self.set_history_home(&mut cmd)?;
        }
        for setting in mode.defaults(&self.dir, &account) {
            cmd.arg("-c").arg(setting);
        }
        cmd.args(&raw[raw.len() - args.len()..]);
        Err(cmd.exec().into())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = async { Launcher::new()?.run().await }.await {
        eprintln!("[codex] {e:#}");
        std::process::exit(1);
    }
}
