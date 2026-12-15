use crate::{
    Launcher, env_path, read_json,
    server::{Server, display_time},
    terminal,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::timeout,
};

const USAGE: &str = "Usage: codex accounts [add | import]\n       codex --account EMAIL[:PLAN] [COMMAND]\n       codex --account NAME login --device-auth";
const RESERVED: &[&str] = &[
    "auto", "default", "codex1", "codex2", "snu", "research", "personal",
];

fn valid(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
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
    Usage,
    Auto,
    Identity,
}

// Detect replaced logins and changed provider settings without opening credentials.
fn label_key(home: &Path) -> Option<Value> {
    let stamp = |file: &str| {
        let m = home.join(file).metadata().ok()?;
        Some(json!([
            m.dev(),
            m.ino(),
            m.ctime(),
            m.ctime_nsec(),
            m.len()
        ]))
    };
    Some(json!([stamp("auth.json")?, stamp("config.toml")]))
}

async fn live_usage(server: &mut Server) -> Result<Value> {
    server
        .request(
            "account/rateLimits/read",
            json!({"excludeResetCreditDetails":true}),
        )
        .await
}

fn codex_limits(report: &Value) -> &Value {
    report["rateLimitsByLimitId"]
        .get("codex")
        .filter(|v| !v.is_null())
        .unwrap_or(&report["rateLimits"])
}

#[derive(Default)]
struct Login {
    name: String,
    dir: PathBuf,
    email: String,
    plan: String,
    label: String,
    workspace: String,
    key: Option<(String, String)>,
    status: String,
    remaining: f64,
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

fn window(w: &Value, left: f64) -> String {
    let duration = match w["windowDurationMins"].as_u64().unwrap_or_default() {
        0 => "window".into(),
        m if m % 1440 == 0 => format!("{}d", m / 1440),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    };
    let reset = w["resetsAt"]
        .as_i64()
        .filter(|n| *n != 0)
        .map(|n| format!(" (reset {})", display_time(n)))
        .unwrap_or_default();
    format!("{duration} {left}% left{reset}")
}

impl Login {
    fn cached_label(path: &Path, key: &Value) -> Option<Self> {
        let age = path.metadata().ok()?.modified().ok()?.elapsed().ok()?;
        if age >= Duration::from_secs(24 * 3600) {
            return None;
        }
        let cached = read_json(path);
        if cached.get("key")? != key {
            return None;
        }
        let email = cached["email"].as_str()?;
        let plan = cached["plan"].as_str()?;
        if email.is_empty() || email.chars().chain(plan.chars()).any(char::is_control) {
            return None;
        }
        Some(Self {
            email: email.into(),
            plan: plan.into(),
            ..Self::default()
        })
    }

    fn save_label(&self, path: &Path, key: &Value) -> Result<()> {
        save(
            path,
            &json!({"key":key, "email":self.email, "plan":self.plan}),
        )
    }

    fn usage(&mut self, report: &Value) {
        let limits = codex_limits(report);
        let plan = limits["planType"].as_str().unwrap_or(&self.plan);
        let allowed = report["ordinaryUsageAllowed"].as_bool();
        let capped = limits["spendControlReached"] == true;
        let reason = &limits["rateLimitReachedType"];
        let limited = !reason.is_null() && reason != "" && reason != false;
        let mut details = Vec::new();
        let mut remaining = 100.0_f64;
        for w in [&limits["primary"], &limits["secondary"]] {
            if w.is_null() {
                continue;
            }
            let Some(used) = w["usedPercent"].as_f64().filter(|n| *n >= 0.) else {
                details.clear();
                break;
            };
            let left = (100. - used).max(0.);
            remaining = remaining.min(left);
            details.push(window(w, left));
        }
        // Require explicit eligibility and a usable report for every window.
        self.remaining = 0.;
        if details.is_empty() {
            details.push("usage unavailable".into());
        } else if allowed == Some(true)
            && !limited
            && !capped
            && matches!(limits["limitId"].as_str(), None | Some("" | "codex"))
        {
            self.remaining = remaining;
        }
        if capped {
            details.push("workspace spending limit reached".into());
        }
        if limited || allowed == Some(false) {
            details.push("usage limited".into());
        }
        self.status = format!("signed in ({plan})\t{}", details.join(", "));
    }

    fn suggested_name(&self, parent: &Path) -> String {
        let slug = |s: &str| {
            s.to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-")
        };
        let workspace = slug(&self.workspace);
        let workspace = workspace.strip_suffix("-chatgpt-edu").unwrap_or(&workspace);
        let plan = slug(&self.plan);
        let name = if self.plan == "sci" {
            "research"
        } else if !workspace.is_empty() {
            workspace
        } else if !plan.is_empty() {
            &plan
        } else {
            "personal"
        };
        let taken = |s: &str| RESERVED.contains(&s) || parent.join(s).symlink_metadata().is_ok();
        let base = &name[..name.len().min(32)];
        if !taken(base) {
            return base.into();
        }
        let domain = slug(
            self.email
                .split_once('@')
                .and_then(|(_, s)| s.split('.').next())
                .unwrap_or(""),
        );
        let alt = if domain.is_empty() {
            base.to_owned()
        } else {
            format!("{base:.20}-{domain:.11}")
        };
        if !taken(&alt) {
            return alt;
        }
        for i in 2.. {
            let suffix = format!("-{i}");
            let name = format!("{}{}", &alt[..alt.len().min(32 - suffix.len())], suffix);
            if !taken(&name) {
                return name;
            }
        }
        unreachable!()
    }
}

impl Launcher {
    fn fixed(&self) -> [(&'static str, PathBuf); 3] {
        [
            ("snu", self.root.clone()),
            (
                "research",
                env_path("CODEX_RESEARCH_HOME")
                    .or_else(|| env_path("CODEX1_HOME"))
                    .unwrap_or_else(|| self.home.join(".codex1")),
            ),
            (
                "personal",
                env_path("CODEX2_HOME")
                    .or_else(|| env_path("CODEX_PERSONAL_HOME"))
                    .unwrap_or_else(|| self.home.join(".codex-personal")),
            ),
        ]
    }

    pub fn homes(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut homes: Vec<_> = self
            .fixed()
            .into_iter()
            .map(|(name, dir)| (name.to_owned(), dir))
            .collect();
        let parent = self.root.join("accounts");
        if parent.is_dir() {
            let mut extra = Vec::new();
            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if valid(&name)
                    && name != "auto"
                    && !homes.iter().any(|(n, _)| n == &name)
                    && entry.file_type()?.is_dir()
                {
                    extra.push((name, entry.path()));
                }
            }
            extra.sort();
            homes.extend(extra);
        }
        let mut seen = HashSet::new();
        homes.retain(|(_, dir)| dir.is_dir() && dir.canonicalize().is_ok_and(|p| seen.insert(p)));
        Ok(homes)
    }

    async fn read(&self, dir: &Path, query: Query) -> Result<Login> {
        self.rpc(dir, query == Query::Identity, async |server| {
            let data = server
                .request("account/read", json!({"refreshToken":false}))
                .await?;
            let account = &data["account"];
            let mut login = Login::default();
            match account["type"].as_str() {
                None => login.status = "signed out".into(),
                Some("chatgpt") => {
                    login.email = account["email"].as_str().unwrap_or_default().to_lowercase();
                    login.plan = account["planType"].as_str().unwrap_or("ChatGPT").into();
                    match query {
                        Query::Email => {}
                        Query::Identity => {
                            login.workspace =
                                account["workspaceName"].as_str().unwrap_or_default().into();
                            let key = data["userId"]
                                .as_str()
                                .zip(data["workspaceRouting"]["chatgptAccountId"].as_str())
                                .filter(|(u, w)| !u.is_empty() && !w.is_empty())
                                .context("로그인한 사용자와 워크스페이스를 확인할 수 없습니다.")?;
                            login.key = Some((key.0.into(), key.1.into()));
                        }
                        Query::Usage | Query::Auto => {
                            login.usage(&live_usage(server).await.unwrap_or_default());
                        }
                    }
                }
                Some(kind) => login.status = format!("signed in ({kind})"),
            }
            Ok(login)
        })
        .await
    }

    async fn lookup(&self, name: &str, dir: &Path, query: Query) -> Result<Login> {
        if !matches!(query, Query::Auto | Query::Usage) {
            return self.read(dir, query).await;
        }
        let path = self.cache.join("account-labels").join(name);
        let key = label_key(dir);
        if query == Query::Auto
            && let Some(mut login) = key.as_ref().and_then(|k| Login::cached_label(&path, k))
        {
            // Only the display label is reusable. Revalidate every usage window on each launch.
            let report = self.rpc(dir, false, live_usage).await.unwrap_or_default();
            let plan = codex_limits(&report)["planType"].as_str();
            if label_key(dir) == key && plan.is_none_or(|p| p == login.plan) {
                login.usage(&report);
                return Ok(login);
            }
        }
        let login = self.read(dir, query).await?;
        if let Some(key) = key
            && !login.email.is_empty()
            && label_key(dir).as_ref() == Some(&key)
        {
            let _ = login.save_label(&path, &key);
        } else {
            let _ = fs::remove_file(path);
        }
        Ok(login)
    }

    async fn logins(&self, query: Query, first: Option<&Path>) -> Result<Vec<Login>> {
        let mut homes = self.homes()?;
        let mut logins = Vec::new();
        if let Some(index) = homes
            .iter()
            .position(|(_, dir)| Some(dir.as_path()) == first)
        {
            let (name, dir) = homes.remove(index);
            let info = self.lookup(&name, &dir, query).await.unwrap_or_default();
            logins.push(Login { name, dir, ..info });
        }
        // Other logins only need cached labels for disambiguating the email.
        let chosen = logins.first().is_some_and(|login| login.remaining > 0.);
        logins.extend(
            join_all(homes.into_iter().map(|(name, dir)| async move {
                let info = if chosen {
                    let path = self.cache.join("account-labels").join(&name);
                    label_key(&dir)
                        .and_then(|k| Login::cached_label(&path, &k))
                        .unwrap_or_default()
                } else {
                    self.lookup(&name, &dir, query).await.unwrap_or_default()
                };
                Login { name, dir, ..info }
            }))
            .await,
        );
        label(&mut logins);
        Ok(logins)
    }

    fn last_path(&self) -> PathBuf {
        self.cache.join("account-labels/last.json")
    }

    pub fn managed(&self, dir: &Path) -> Result<Option<String>> {
        let Ok(dir) = dir.canonicalize() else {
            return Ok(None);
        };
        Ok(self.homes()?.into_iter().find_map(|(name, home)| {
            home.canonicalize()
                .is_ok_and(|path| path == dir)
                .then_some(name)
        }))
    }

    pub fn remember(&self, dir: &Path) -> Result<()> {
        let path = self.last_path();
        if let Some(name) = self.managed(dir)?
            && read_json(&path) != name
        {
            save(&path, &Value::String(name))?;
        }
        Ok(())
    }

    pub fn preview(&self) -> Option<(PathBuf, bool)> {
        let last = read_json(&self.last_path());
        let mut homes = self.homes().ok()?;
        // arg0 reads .env before terminal initialization. Never mix login environments.
        if homes.iter().any(|(_, home)| home.join(".env").exists()) {
            return None;
        }
        homes.retain(|(_, dir)| dir.join("auth.json").is_file());
        let index = homes.iter().position(|(name, _)| last == *name);
        let (_, dir) = homes.get(index.unwrap_or_default())?;
        Some((dir.clone(), index.is_some()))
    }

    pub async fn best(&self, first: Option<&Path>) -> Result<(PathBuf, String)> {
        let mut best: Option<Login> = None;
        for login in self.logins(Query::Auto, first).await? {
            if login.remaining > best.as_ref().map_or(0., |b| b.remaining) {
                best = Some(login);
            }
        }
        let login = best.context("사용 가능한 계정을 확인할 수 없습니다. codex accounts에서 로그인과 잔여량을 확인하세요.")?;
        Ok((login.dir, login.label))
    }

    pub async fn select(&self, name: &str, args: &[&str]) -> Result<PathBuf> {
        if name == "auto" {
            let (dir, label) = self.best(None).await?;
            eprintln!("[codex] Account: {label}");
            return Ok(dir);
        }
        if name.contains('@') {
            let key = name.to_lowercase();
            let mut matches: Vec<_> = self
                .logins(Query::Email, None)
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
        ensure!(
            valid(name),
            "Usage: codex --account NAME [COMMAND]. Use 1–32 lowercase letters, digits, hyphens or underscores, starting with a letter or digit."
        );
        let named = self.root.join("accounts").join(name);
        let key = if named.exists() {
            name
        } else {
            match name {
                "default" => "snu",
                "codex1" => "research",
                "codex2" => "personal",
                _ => name,
            }
        };
        let dir = self
            .fixed()
            .into_iter()
            .find(|(n, _)| *n == key)
            .map_or(named, |(_, p)| p);
        if !dir.exists() {
            ensure!(
                args.first() == Some(&"login")
                    && !args
                        .iter()
                        .any(|a| matches!(*a, "status" | "help" | "-h" | "--help")),
                "Unknown account '{name}'. To register it, run: codex --account {name} login --device-auth"
            );
            mkdir(&dir)?;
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
        let mut login = self.read(temp.path(), Query::Identity).await?;
        ensure!(
            login.key.is_some() && temp.path().join("auth.json").is_file(),
            "ChatGPT 파일 로그인이 필요합니다."
        );
        let mut saved = self.logins(Query::Identity, None).await?;
        if let Some(dup) = saved.iter().find(|a| a.key == login.key) {
            println!("이미 등록된 계정입니다. {}", dup.label);
            return Ok(true);
        }
        login.name = login.suggested_name(parent);
        fs::rename(temp.path(), parent.join(&login.name))?;
        saved.push(login);
        label(&mut saved);
        let id = &saved.last().unwrap().label;
        println!("등록 완료 · {id}  (codex --account {id} resume)");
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
            [] => {
                for login in self.logins(Query::Usage, None).await? {
                    let mut status = login.status;
                    if status.is_empty() {
                        let mut cmd = self.for_account(&login.dir);
                        cmd.args(["login", "status"])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        let signed_in = matches!(timeout(Duration::from_secs(5), cmd.status()).await, Ok(Ok(s)) if s.success());
                        status = if signed_in {
                            "signed in\tusage unavailable"
                        } else {
                            "status unavailable"
                        }
                        .into();
                    }
                    println!("{}\t{status}", login.label);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn startup_checks_the_last_login_then_only_the_remaining_logins() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let launcher = Launcher {
            home: home.into(),
            root: home.join(".codex"),
            cache: home.join("cache"),
            native: home.join("fixture"),
            ..Launcher::new()?
        };
        let first = launcher.root.join("accounts/alpha");
        let last = launcher.root.join("accounts/beta");
        for dir in [&first, &last] {
            mkdir(dir)?;
            fs::write(dir.join("auth.json"), "fixture")?;
        }
        fs::write(
            &launcher.native,
            r#"#!/bin/sh
cd "$(dirname "$0")"
echo "${CODEX_HOME##*/}" >> calls
read -r init
echo '{"id":1,"result":{}}'
read -r initialized
read -r request
id=2
case "$request" in
  *account/read*)
    echo '{"id":2,"result":{"account":{"type":"chatgpt","email":"a@example.org","planType":"sci"}}}'
    read -r request
    id=3 ;;
esac
used=100
case "${CODEX_HOME##*/}" in alpha) used=4 ;; beta) test -e capped || used=75 ;; esac
echo '{"id":'$id',"result":{"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":'$used'}}}}'
"#,
        )?;
        fs::set_permissions(&launcher.native, fs::Permissions::from_mode(0o700))?;
        save(&launcher.last_path(), &json!("../../unknown"))?;
        assert_eq!(launcher.preview(), Some((first.clone(), false)));
        launcher.remember(&last)?;
        assert_eq!(launcher.preview(), Some((last.clone(), true)));
        assert_eq!(launcher.best(Some(&last)).await?.0, last);
        assert_eq!(fs::read_to_string(home.join("calls"))?, "beta\n");
        fs::write(home.join("capped"), "")?;
        assert_eq!(launcher.best(Some(&last)).await?.0, first);
        let calls = fs::read_to_string(home.join("calls"))?;
        assert_eq!(calls.lines().filter(|&s| s == "beta").count(), 2);
        assert_eq!(calls.lines().filter(|&s| s == "alpha").count(), 1);
        fs::write(first.join(".env"), "")?;
        assert!(launcher.preview().is_none());
        Ok(())
    }

    #[test]
    fn cached_labels_never_grant_usage_or_survive_login_changes() -> Result<()> {
        let home = tempfile::tempdir()?;
        let auth = home.path().join("auth.json");
        let path = home.path().join("label");
        fs::write(&auth, "fixture")?;
        let key = label_key(home.path()).unwrap();
        let login = Login {
            email: "a@example.org".into(),
            plan: "sci".into(),
            remaining: 100.,
            ..Login::default()
        };
        login.save_label(&path, &key)?;
        assert_eq!(path.metadata()?.mode() & 0o077, 0);
        let cached = Login::cached_label(&path, &key).unwrap();
        assert_eq!(cached.email, login.email);
        assert_eq!(cached.remaining, 0.);
        assert_eq!(read_json(&path).as_object().unwrap().len(), 3);
        fs::write(&auth, "different login")?;
        assert!(Login::cached_label(&path, &label_key(home.path()).unwrap()).is_none());
        fs::remove_file(auth)?;
        assert!(label_key(home.path()).is_none());
        fs::File::open(&path)?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        assert!(Login::cached_label(&path, &key).is_none());
        fs::write(&path, "{")?;
        assert!(Login::cached_label(&path, &key).is_none());
        Ok(())
    }

    #[test]
    fn select_by_email_then_plan_then_local_name() {
        let mut logins =
            [("snu", "sci"), ("personal", "free"), ("lab", "sci")].map(|(name, plan)| Login {
                name: name.into(),
                plan: plan.into(),
                email: "a@example.org".into(),
                ..Login::default()
            });
        label(&mut logins[..1]);
        assert_eq!(logins[0].label, "a@example.org");
        label(&mut logins);
        assert_eq!(logins[1].label, "a@example.org:free");
        assert_eq!(logins[2].label, "a@example.org:sci:lab");
    }

    #[test]
    fn usage_needs_server_confirmation_and_all_windows() {
        let mut login = Login::default();
        let mut report = json!({"ordinaryUsageAllowed":true, "rateLimits":{
            "limitId":"codex", "primary":{"usedPercent":10}, "secondary":{"usedPercent":85}
        }});
        login.usage(&report);
        assert_eq!(login.remaining, 15.);
        for change in [
            json!({"secondary":{}}),
            json!({"primary":{"usedPercent":100}}),
            json!({"spendControlReached":true}),
            json!({"rateLimitReachedType":"weekly"}),
            json!({"limitId":"other"}),
        ] {
            let mut modified = report.clone();
            modified["rateLimits"]
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            login.usage(&modified);
            assert_eq!(login.remaining, 0.);
        }
        report["ordinaryUsageAllowed"] = Value::Null;
        login.usage(&report);
        assert_eq!(login.remaining, 0.);
    }

    #[test]
    fn managed_names_are_single_path_components() {
        for name in ["", "../other", "/home", ".login-a", "A", "name with spaces"] {
            assert!(!valid(name));
        }
        let tmp = tempfile::tempdir().unwrap();
        let login = Login {
            plan: "sci".into(),
            email: "a@example.org".into(),
            ..Login::default()
        };
        let name = login.suggested_name(tmp.path());
        assert_eq!(name, "research-example");
        mkdir(&tmp.path().join(name)).unwrap();
        assert_eq!(login.suggested_name(tmp.path()), "research-example-2");
    }
}
