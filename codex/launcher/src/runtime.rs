//! Resolve the installed CLI and configure native or patched commands.
use crate::{Launcher, env_path, read_json, set_home};
use anyhow::{Context, Result, bail};
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{process, time::timeout};

fn executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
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

impl Launcher {
    pub(crate) fn new() -> Result<Self> {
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
        Ok(Self { home, root, cache, dir, package, native, version })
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

    pub(crate) fn for_account(&self, dir: &Path) -> process::Command {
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

    pub(crate) async fn command(&self, history: bool, media: bool) -> Result<Command> {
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
                    cmd.env("CODEX_INLINE_CELL_WIDTH", w).env("CODEX_INLINE_CELL_HEIGHT", h);
                } else {
                    eprintln!(
                        "[codex-inline] 이 tmux pane의 네이티브 Sixel 지원/셀 크기를 확인할 수 없어 문자 렌더링을 사용합니다."
                    );
                    cmd.env("CODEX_INLINE_MEDIA", "0").env_remove("CODEX_INLINE_RENDERER");
                }
            }
        }
        Ok(cmd)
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
    let out = timeout(Duration::from_secs(2), tmux.output()).await.ok()?.ok()?;
    let parts: Vec<_> = std::str::from_utf8(&out.stdout).ok()?.trim().split('|').collect();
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
