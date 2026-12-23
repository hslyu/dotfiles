mod balance;
mod probe;
mod settings;
#[cfg(test)]
mod tests;

use crate::{Launcher, read_json, terminal};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::{
        fs::{DirBuilderExt, symlink},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "Usage: codex accounts [--refresh | add | import | link | apps]\n       codex --with-app APP[,APP...] [COMMAND]\n       codex-NAME [COMMAND]\n       codex --account EMAIL[:PLAN] [COMMAND]\n       codex --account NAME login --device-auth";
const RESERVED: &[&str] = &[
    "auto",
    "default",
    "native",
    "update",
    "launcher",
    "backups",
    "last.json",
];

fn valid(name: &str) -> bool {
    (1..=96).contains(&name.len())
        && !RESERVED.contains(&name)
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'+')
        })
}

fn mkdir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    Ok(())
}

fn save(path: &Path, value: &Value) -> Result<()> {
    let parent = path.parent().context("Missing cache directory")?;
    mkdir(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.persist(path)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Query {
    Email,
    List,
    Auto,
    AutoWithApps,
    Apps,
    Identity,
}

#[derive(Default)]
struct Login {
    name: String,
    dir: PathBuf,
    email: String,
    plan: String,
    label: String,
    key: Option<(String, String)>,
    status: String,
    remaining: f64,
    measured: bool,
    apps: Option<Vec<String>>,
}

fn label(logins: &mut [Login]) {
    let mut counts = HashMap::new();
    for login in logins.iter().filter(|a| !a.email.is_empty()) {
        for key in [
            login.email.clone(),
            format!("{}:{}", login.email, login.plan),
        ] {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    for a in logins {
        a.label = if a.email.is_empty() {
            a.name.clone()
        } else if counts[&a.email] == 1 {
            a.email.clone()
        } else {
            let key = format!("{}:{}", a.email, a.plan);
            if counts[&key] == 1 {
                key
            } else {
                format!("{key}:{}", a.name)
            }
        };
    }
}

impl Launcher {
    fn default_name(&self) -> String {
        read_json(&self.root.join("accounts/.default"))
            .as_str()
            .filter(|s| valid(s))
            .unwrap_or("default")
            .to_owned()
    }

    fn shortcut(&self, name: &str) -> PathBuf {
        self.dir.join("../../bin").join(format!("codex-{name}"))
    }

    fn link_account(&self, name: &str, dir: &Path) -> Result<()> {
        ensure!(valid(name), "Invalid account name: {name}");
        let links = [
            (self.shortcut(name), self.dir.join("launcher")),
            (self.home.join(format!(".codex-{name}")), dir.to_owned()),
        ];
        for (path, target) in &links {
            ensure!(
                path.symlink_metadata().is_err() || fs::read_link(path).is_ok_and(|v| v == *target),
                "Refusing to overwrite {}",
                path.display()
            );
        }
        self.share_settings(dir)?;
        for (path, target) in links {
            if !path.is_symlink() {
                symlink(target, &path)
                    .with_context(|| format!("Cannot create {}", path.display()))?;
            }
        }
        Ok(())
    }

    fn new_name(&self, login: &Login) -> String {
        let default = self.default_name();
        let accounts = self.root.join("accounts");
        let clean = |s: &str| {
            s.to_ascii_lowercase().replace(
                |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '_' | '+' | '-'),
                "-",
            )
        };
        let email = clean(login.email.split('@').next().unwrap_or_default());
        let user = email.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let user = if user.is_empty() { "account" } else { user };
        let plan = clean(&login.plan);
        let base = format!("{user:.64}");
        let alt = format!("{base}-{plan:.20}");
        [base, alt.clone()]
            .into_iter()
            .chain((2..).map(|i| format!("{alt}-{i}")))
            .find(|name| {
                valid(name)
                    && *name != default
                    && accounts.join(name).symlink_metadata().is_err()
                    && self
                        .home
                        .join(format!(".codex-{name}"))
                        .symlink_metadata()
                        .is_err()
                    && self.shortcut(name).symlink_metadata().is_err()
            })
            .unwrap()
    }

    pub fn homes(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut homes = vec![(self.default_name(), self.root.clone())];
        let parent = self.root.join("accounts");
        if parent.is_dir() {
            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if valid(&name) && entry.file_type()?.is_dir() {
                    ensure!(name != homes[0].0, "Duplicate account name: {name}");
                    homes.push((name, entry.path()));
                }
            }
            homes[1..].sort();
        }
        homes.retain(|(_, dir)| dir.is_dir());
        Ok(homes)
    }

    pub fn is_managed(&self, dir: &Path) -> Result<bool> {
        let Ok(dir) = dir.canonicalize() else {
            return Ok(false);
        };
        Ok(self
            .homes()?
            .into_iter()
            .any(|(_, home)| home.canonicalize().is_ok_and(|path| path == dir)))
    }

    pub fn preview(&self) -> Option<PathBuf> {
        let homes = self.homes().ok()?;
        // arg0 reads .env before terminal initialization. Never mix login environments.
        if homes.iter().any(|(_, home)| home.join(".env").exists()) {
            return None;
        }
        homes
            .into_iter()
            .map(|(_, dir)| dir)
            .find(|dir| dir.join("auth.json").is_file())
    }

    pub async fn best_account(&self) -> Result<(PathBuf, String)> {
        self.best_with_apps(&[]).await
    }

    pub async fn best_with_apps(&self, required: &[&str]) -> Result<(PathBuf, String)> {
        let logins = if required.is_empty() {
            self.usage_logins(false).await?
        } else {
            self.logins(Query::AutoWithApps).await?
        };
        // A strict comparison keeps the first login when remaining usage ties.
        let mut best: Option<Login> = None;
        for login in logins {
            if login.remaining <= best.as_ref().map_or(0., |b| b.remaining) {
                continue;
            }
            let apps = login.apps.as_deref().unwrap_or_default();
            if required
                .iter()
                .all(|name| apps.iter().any(|app| app.eq_ignore_ascii_case(name)))
            {
                best = Some(login);
            }
        }
        if best.is_none() && !required.is_empty() {
            bail!(
                "요청한 앱을 사용할 수 있고 잔여량이 있는 계정을 확인하지 못했습니다. codex accounts apps 및 codex accounts로 확인하세요."
            );
        }
        let login = best.context("사용 가능한 계정을 확인할 수 없습니다. codex accounts에서 로그인과 잔여량을 확인하세요.")?;
        Ok((login.dir, login.label))
    }

    pub async fn select(&self, name: &str, args: &[&str]) -> Result<PathBuf> {
        if name == "auto" {
            let (dir, label) = self.best_account().await?;
            eprintln!("[codex] Account: {label}");
            return Ok(dir);
        }
        if name.contains('@') {
            let key = name.to_lowercase();
            let mut matches: Vec<_> = self
                .logins(Query::Email)
                .await?
                .into_iter()
                .filter(|a| {
                    !a.email.is_empty()
                        && (key == a.email
                            || key == a.label
                            || key == format!("{}:{}", a.email, a.plan))
                })
                .collect();
            ensure!(
                !matches.is_empty(),
                "해당 이메일 또는 워크스페이스를 찾지 못했습니다. codex accounts로 확인하세요."
            );
            ensure!(
                matches.len() == 1,
                "워크스페이스를 선택하세요. {}",
                matches
                    .iter()
                    .map(|a| a.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return Ok(matches.remove(0).dir);
        }
        if name == "default" || name == self.default_name() {
            return Ok(self.root.clone());
        }
        ensure!(valid(name), "Invalid or reserved account name: {name}");
        let dir = self.root.join("accounts").join(name);
        ensure!(!dir.is_symlink(), "Account home must be a directory");
        if !dir.exists() {
            ensure!(
                args.first() == Some(&"login")
                    && !args
                        .iter()
                        .any(|a| matches!(*a, "status" | "help" | "-h" | "--help")),
                "Unknown account '{name}'. To register it, run: codex --account {name} login --device-auth"
            );
            mkdir(&dir)?;
            if let Err(e) = self.link_account(name, &dir) {
                let _ = fs::remove_dir(&dir);
                return Err(e);
            }
        }
        ensure!(
            dir.is_dir(),
            "Account home is not a directory: {}",
            dir.display()
        );
        Ok(dir)
    }

    async fn register(&self, parent: &Path) -> Result<bool> {
        println!("\n새 계정으로 로그인하세요. 모두 등록했으면 Ctrl+C로 종료하세요.");
        let temp = tempfile::Builder::new()
            .prefix(".login-")
            .tempdir_in(parent)?;
        self.share_settings(temp.path())?;
        let status = self
            .for_account(temp.path())
            .args(["login", "--device-auth"])
            .status()
            .await?;
        if status.signal() == Some(2) || status.code() == Some(130) {
            return Ok(false);
        }
        ensure!(
            status.success(),
            "로그인에 실패했습니다. codex accounts add로 다시 시작하세요."
        );
        let mut login = self
            .rpc(temp.path(), true, async |server| {
                Login::read(server, Query::Identity).await
            })
            .await?;
        ensure!(
            login.key.is_some() && temp.path().join("auth.json").is_file(),
            "ChatGPT 파일 로그인이 필요합니다."
        );
        let mut saved = self.logins(Query::Identity).await?;
        if let Some(dup) = saved.iter().find(|a| a.key == login.key) {
            println!("이미 등록된 계정입니다. {}", dup.label);
            return Ok(true);
        }
        login.name = self.new_name(&login);
        let path = parent.join(&login.name);
        fs::rename(temp.path(), &path)?;
        self.link_account(&login.name, &path)?;
        saved.push(login);
        label(&mut saved);
        let account = saved.last().unwrap();
        println!(
            "등록 완료 · {}  (codex-{} resume)",
            account.label, account.name
        );
        Ok(true)
    }

    async fn add(&self) -> Result<()> {
        ensure!(terminal(), "터미널에서 codex accounts add를 실행하세요.");
        let parent = self.root.join("accounts");
        mkdir(&parent)?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        loop {
            // Cancellation also covers identity checks before the temp directory is published.
            tokio::select! {
                biased;
                _ = interrupt.recv() => break,
                _ = terminate.recv() => break,
                result = self.register(&parent) => if !result? { break },
            }
        }
        println!("\n계정 추가를 종료했습니다.");
        Ok(())
    }

    pub async fn accounts(&self, args: &[&str]) -> Result<()> {
        match args {
            ["--refresh-cache"] => return self.refresh_cache().await,
            ["--balance"] => {
                let current = crate::env_path("CODEX_HOME").context("No active login")?;
                if let Some(name) = self.balance_target(&current).await? {
                    println!("{name}");
                }
            }
            ["--json"] => {
                // The deferred home is a private symlink. Resolve it before
                // comparing logins. Unlike the human listing, never relink here.
                let home = crate::env_path("CODEX_HOME").unwrap_or_else(|| self.root.clone());
                let current = home.canonicalize()?;
                let mut rows = Vec::new();
                for login in self.usage_logins(false).await? {
                    rows.push(json!({
                        "name": login.name,
                        "label": login.label,
                        "current": login.dir.canonicalize()? == current,
                        "remaining": login.remaining,
                        "status": login.status,
                    }));
                }
                println!("{}", Value::Array(rows));
            }
            [] | ["--refresh"] => {
                for mut login in self.usage_logins(!args.is_empty()).await? {
                    if login.name == "default" && !login.email.is_empty() {
                        login.name = self.new_name(&login);
                        save(&self.root.join("accounts/.default"), &json!(login.name))?;
                        self.link_account(&login.name, &login.dir)?;
                    }
                    let command = if login.name == "default" {
                        "codex".to_owned()
                    } else {
                        format!("codex-{}", login.name)
                    };
                    println!("{}\t{}\t{command}", login.label, login.status);
                }
            }
            ["apps"] => {
                for login in self.logins(Query::Apps).await? {
                    let available = match login.apps {
                        None => "unavailable".to_owned(),
                        Some(apps) if apps.is_empty() => "(none)".to_owned(),
                        Some(apps) => apps.join(", "),
                    };
                    println!("{}\t{available}", login.name);
                }
            }
            ["link"] => {
                for (name, dir) in self.homes()? {
                    if name != "default" {
                        self.link_account(&name, &dir)?;
                    }
                }
            }
            ["add"] => return self.add().await,
            ["import"] => {
                use std::os::unix::process::CommandExt;
                let mut cmd = std::process::Command::new("python3");
                cmd.arg(self.dir.join("history.py")).arg(&self.root);
                for (_, dir) in self.homes()? {
                    if dir != self.root {
                        cmd.arg(dir);
                    }
                }
                return Err(cmd.exec().into());
            }
            ["--help" | "-h"] => println!("{USAGE}"),
            _ => bail!(USAGE),
        }
        Ok(())
    }
}
