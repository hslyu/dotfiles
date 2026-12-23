mod accounts;
mod args;
mod server;

use anyhow::{Context, Result, bail, ensure};
use args::Mode;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal},
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::UnixListener,
    process,
    signal::unix::{SignalKind, signal},
    time::timeout,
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
    env::var_os(key)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn read_json(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

// Resolve symlinks before exec so the CLI sees the correct package and code-mode host.
fn runtime(link: &Path, version: &str, history: bool) -> Option<PathBuf> {
    let bin = link.canonicalize().ok()?;
    let root = bin.parent()?.parent()?;
    if !executable(&bin)
        || (history && !root.join("shared-history").is_file())
        || read_json(&root.join("codex-package.json"))["version"] != version
        || !["bin", "codex-resources"]
            .iter()
            .any(|d| executable(&root.join(d).join("codex-code-mode-host")))
    {
        return None;
    }
    Some(bin)
}

fn set_home(cmd: &mut Command, home: &Path) {
    cmd.env("CODEX_HOME", home)
        .env_remove("CODEX_INLINE_SELECT")
        .env_remove("CODEX_SQLITE_HOME")
        .env_remove("CODEX_INLINE_HISTORY_HOME");
}

fn configure_balance(cmd: &mut Command, automatic: bool, resumed: bool) {
    cmd.env_remove("CODEX_INLINE_REBALANCE_TO")
        .env_remove("CODEX_INLINE_BALANCE");
    if (automatic || resumed) && env::var("CODEX_ACCOUNT_BALANCE").as_deref() != Ok("0") {
        cmd.env(
            "CODEX_INLINE_BALANCE",
            if resumed { "resumed" } else { "1" },
        );
    }
}

impl Launcher {
    fn new() -> Result<Self> {
        let home = env::home_dir().context("Cannot find home directory")?;
        let root = home.join(".codex");
        let cache = env_path("XDG_CACHE_HOME")
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| home.join(".cache"))
            .join("codex-inline");
        let dir = env::current_exe()?
            .canonicalize()?
            .parent()
            .context("Missing launcher directory")?
            .to_owned();
        let native = dir.join("../../bin/codex-native");
        let package = native
            .canonicalize()
            .unwrap_or_else(|_| native.clone())
            .parent()
            .and_then(Path::parent)
            .context("Missing Codex package")?
            .to_owned();
        let version = read_json(&package.join("package.json"))["version"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let native = runtime(&dir.join("native"), &version, false).unwrap_or(native);
        Ok(Self {
            home,
            root,
            cache,
            dir,
            package,
            native,
            version,
        })
    }

    fn native(&self) -> Command {
        let mut cmd = Command::new(&self.native);
        if self.native.ends_with("codex") {
            cmd.env("CODEX_MANAGED_BY_NPM", "1")
                .env("CODEX_MANAGED_PACKAGE_ROOT", &self.package)
                .env_remove("CODEX_MANAGED_BY_BUN")
                .env_remove("CODEX_MANAGED_BY_PNPM")
                .env_remove("CODEX_MANAGED_BY_VITE_PLUS");
        }
        cmd
    }

    fn for_account(&self, dir: &Path) -> process::Command {
        let mut cmd = self.native();
        set_home(&mut cmd, dir);
        let mut cmd = process::Command::from(cmd);
        cmd.kill_on_drop(true);
        cmd
    }

    fn patched(&self, history: bool) -> Option<PathBuf> {
        let active = self.cache.join("active");
        // A global npm command can replace the package before our build completes.
        // Only follow the release explicitly selected by a successful update.
        if let Ok(target) = active.join("current").read_link()
            && let Some(version) = target.to_str().and_then(|s| s.strip_prefix("codex-"))
            && !version.contains('/')
            && let Some(bin) = runtime(&active.join(&target), version, history)
        {
            if version != self.version {
                eprintln!(
                    "[codex-inline] Using verified Codex {version} (npm {}). Run codex-update --no-upgrade to retry.",
                    self.version
                );
            }
            return Some(bin);
        }
        let link = active.join(format!("codex-{}", self.version));
        if let Some(bin) = runtime(&link, &self.version, history) {
            return Some(bin);
        }
        // Old installations may have a complete release but no active link yet.
        let mut lookup = Command::new("python3");
        lookup
            .arg(self.dir.join("update.py"))
            .arg("--native")
            .arg(&self.native)
            .arg("--cached-only");
        if history {
            lookup.arg("--shared-history");
        }
        let out = lookup.stderr(Stdio::inherit()).output().ok()?;
        let path = PathBuf::from(std::str::from_utf8(&out.stdout).ok()?.trim());
        (out.status.success() && path.is_file()).then_some(path)
    }

    async fn command(&self, history: bool, media: bool) -> Result<Command> {
        let account_menu = history && media;
        let media = media && env::var("CODEX_INLINE_MEDIA").as_deref() != Ok("0");
        if !history && !media {
            return Ok(self.native());
        }
        let Some(bin) = self.patched(history) else {
            if history {
                bail!("Shared history requires the patched CLI. Run codex-update --no-upgrade.")
            }
            eprintln!(
                "[codex-inline] 패치를 사용할 수 없어 npm 원본 CLI로 실행합니다. codex-update로 적용할 수 있습니다."
            );
            return Ok(self.native());
        };
        let mut cmd = Command::new(bin);
        cmd.env("CODEX_MANAGED_BY_NPM", "1")
            .env_remove("CODEX_INLINE_SELECT")
            .env_remove("CODEX_INLINE_LAUNCHER");
        if account_menu {
            cmd.env("CODEX_INLINE_LAUNCHER", self.dir.join("launcher"));
        }
        if media {
            cmd.env("CODEX_INLINE_MEDIA", "1")
                .env("CODEX_INLINE_RENDERER", self.dir.join("render.py"));
            if env_path("TMUX").is_some() {
                if let Some((w, h)) = tmux_cell().await {
                    cmd.env("CODEX_INLINE_CELL_WIDTH", w)
                        .env("CODEX_INLINE_CELL_HEIGHT", h);
                } else {
                    eprintln!(
                        "[codex-inline] 이 tmux pane의 네이티브 Sixel 지원/셀 크기를 확인할 수 없어 문자 렌더링을 사용합니다."
                    );
                    cmd.env("CODEX_INLINE_MEDIA", "0")
                        .env_remove("CODEX_INLINE_RENDERER");
                }
            }
        }
        Ok(cmd)
    }

    // Paint the real composer while checking usage. Only the launcher can change
    // this private alias, once, before the TUI opens an account-bound session.
    async fn start(&self, mut cmd: Command, mode: &Mode, preview: &Path) -> Result<()> {
        let tmp = tempfile::Builder::new()
            .prefix("start-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.cache)?;
        let home = tmp.path().join("home");
        let socket = tmp.path().join("select");
        let listener = UnixListener::bind(&socket)?;
        symlink(std::path::absolute(preview)?, &home)?;
        set_home(&mut cmd, &home);
        configure_balance(&mut cmd, true, false);
        let root = self.root.canonicalize()?;
        cmd.env("CODEX_INLINE_SELECT", socket)
            .env("CODEX_SQLITE_HOME", &root)
            .env("CODEX_INLINE_HISTORY_HOME", &root);
        // An SSH disconnect can signal just the wrapper. Keep the home alive
        // until the terminal process exits, then let TempDir remove it.
        let mut hup = signal(SignalKind::hangup())?;
        let mut term = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut child = process::Command::from(cmd).kill_on_drop(true).spawn()?;
        let wait = async {
            let sig = tokio::select! {
                status = child.wait() => return status,
                _ = hup.recv() => Signal::HUP,
                _ = term.recv() => Signal::TERM,
                _ = interrupt.recv() => Signal::INT,
            };
            if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id as i32)) {
                let _ = kill_process(pid, sig);
            }
            child.wait().await
        };
        tokio::pin!(wait);
        let select = async {
            let (client, choice) = tokio::join!(listener.accept(), self.best_account());
            let (mut stream, _) = client?;
            let result = choice.and_then(|(dir, label)| {
                if dir != preview {
                    let next = tmp.path().join("next");
                    symlink(std::path::absolute(&dir)?, &next)?;
                    fs::rename(next, &home)?;
                }
                Ok((label, mode.defaults(&self.dir, &dir)))
            });
            let data = match result {
                Ok(selection) => serde_json::json!({"Ok": selection}),
                Err(error) => serde_json::json!({"Err": error.to_string()}),
            };
            stream.write_all(&serde_json::to_vec(&data)?).await?;
            Ok::<_, anyhow::Error>(())
        };
        let status = tokio::select! {
            status = &mut wait => status?,
            result = select => { result?; wait.await? }
        };
        drop(tmp);
        std::process::exit(
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)),
        )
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
        ensure!(
            shortcut.is_none()
                || !args
                    .first()
                    .is_some_and(|s| *s == "--account" || s.starts_with("--account=")),
            "Use codex --account to choose a different login."
        );
        let mut required = Vec::new();
        let (mut name, args) = match args.as_slice() {
            ["--with-app", apps, rest @ ..] => {
                ensure!(
                    shortcut.is_none(),
                    "Use codex --with-app without an account shortcut."
                );
                required = apps.split(',').map(str::trim).collect();
                ensure!(
                    required
                        .iter()
                        .all(|s| !s.is_empty() && !s.starts_with('-')),
                    "Usage: codex --with-app APP[,APP...] [COMMAND]"
                );
                (Some("auto"), rest)
            }
            ["--with-app"] => bail!("Usage: codex --with-app APP[,APP...] [COMMAND]"),
            ["accounts", rest @ ..] => return self.accounts(rest).await,
            ["chats", rest @ ..] => return self.chats(rest, shared).await,
            ["--account", account, rest @ ..] => (Some(*account), rest),
            ["--account"] => bail!("Usage: codex --account EMAIL[:PLAN] [COMMAND]"),
            [first, rest @ ..] if first.starts_with("--account=") => (Some(&first[10..]), rest),
            args => (shortcut, args),
        };
        let mode = Mode::parse(args);
        // Profiles may have been created since the last accounts link.
        if mode.profile {
            for (_, home) in self.homes()? {
                self.share_settings(&home)?;
            }
        }
        let inherited = env_path("CODEX_HOME");
        if name.is_none() && shared && mode.interactive && inherited.is_none() {
            if terminal()
                && let Some(preview) = self.preview()
            {
                let mut cmd = self.command(true, true).await?;
                if Path::new(cmd.get_program())
                    .with_file_name("deferred-account")
                    .is_file()
                {
                    cmd.args(&raw);
                    return self.start(cmd, &mode, &preview).await;
                }
            }
            name = Some("auto");
        }
        if name == Some("auto") {
            ensure!(shared, "Enable shared history with codex accounts import.");
            ensure!(mode.auto, "Choose a named account for this command.");
        }
        let account = match name {
            Some("auto") if !required.is_empty() => {
                let (dir, label) = self.best_with_apps(&required).await?;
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
        let mut cmd = self
            .command(history, mode.interactive && terminal())
            .await?;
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
            let root = self.root.canonicalize()?;
            cmd.env("CODEX_SQLITE_HOME", &root)
                .env("CODEX_INLINE_HISTORY_HOME", &root);
        }
        for setting in mode.defaults(&self.dir, &account) {
            cmd.arg("-c").arg(setting);
        }
        cmd.args(&raw[raw.len() - args.len()..]);
        Err(cmd.exec().into())
    }
}

async fn tmux_cell() -> Option<(String, String)> {
    let pane = env::var("TMUX_PANE").ok()?;
    let digits = pane.strip_prefix('%')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut tmux = process::Command::new("tmux");
    tmux.args([
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{sixel_support}|#{client_termfeatures}|#{client_cell_width}|#{client_cell_height}",
    ])
    .stdin(Stdio::null())
    .kill_on_drop(true);
    let out = timeout(Duration::from_secs(2), tmux.output())
        .await
        .ok()?
        .ok()?;
    let parts: Vec<_> = std::str::from_utf8(&out.stdout)
        .ok()?
        .trim()
        .split('|')
        .collect();
    let ["1", features, width, height] = parts.as_slice() else {
        return None;
    };
    let valid = |s: &str| s.parse::<u8>().is_ok_and(|v| (4..=96).contains(&v));
    (out.status.success()
        && features.split(',').any(|f| f == "sixel")
        && valid(width)
        && valid(height))
    .then(|| (width.to_string(), height.to_string()))
}

#[test]
fn verified_runtime_survives_npm_change_and_checks_its_own_package() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = Launcher {
        cache: tmp.path().to_owned(),
        version: "0.181.0".into(),
        ..Launcher::new()?
    };
    let active = launcher.cache.join("active");
    fs::create_dir(&active)?;
    for version in ["0.180.0", "0.181.0"] {
        let root = launcher.cache.join(version);
        fs::create_dir_all(root.join("bin"))?;
        fs::write(
            root.join("codex-package.json"),
            serde_json::json!({"version": version}).to_string(),
        )?;
        for file in ["codex", "codex-code-mode-host"] {
            let path = root.join("bin").join(file);
            fs::write(&path, "")?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        fs::write(root.join("shared-history"), "")?;
        symlink(
            root.join("bin/codex"),
            active.join(format!("codex-{version}")),
        )?;
    }
    let old = launcher.cache.join("0.180.0");
    let new = launcher.cache.join("0.181.0/bin/codex");
    symlink("codex-0.180.0", active.join("current"))?;
    assert_eq!(launcher.patched(true), Some(old.join("bin/codex")));
    fs::remove_file(old.join("shared-history"))?;
    assert_eq!(launcher.patched(true), Some(new.clone()));
    assert_eq!(launcher.patched(false), Some(old.join("bin/codex")));
    fs::remove_file(old.join("bin/codex-code-mode-host"))?;
    assert_eq!(launcher.patched(false), Some(new));
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = async { Launcher::new()?.run().await }.await {
        eprintln!("[codex] {e:#}");
        std::process::exit(1);
    }
}
