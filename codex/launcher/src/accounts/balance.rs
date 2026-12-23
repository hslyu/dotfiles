//! Share usage across startup, the account menu and post-turn checks.
//! Readers never take the network lock when a usable snapshot exists.
use super::{Launcher, Login, Query, label, mkdir, probe::label_key, read_json, save};
use anyhow::{Result, ensure};
use rustix::fs::{FlockOperation, flock};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

const REFRESH_AFTER: u64 = 90;
const MAX_AGE: u64 = 300;
const MIN_LEAD: f64 = 2.0;

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn lock(path: &Path, wait: bool) -> Result<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    let op = if wait {
        FlockOperation::LockExclusive
    } else {
        FlockOperation::NonBlockingLockExclusive
    };
    match flock(&file, op) {
        Ok(()) => Ok(Some(file)),
        Err(rustix::io::Errno::WOULDBLOCK) if !wait => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn choose(logins: &[Login], current: &Path, assigned: &Value) -> Option<String> {
    let me = logins
        .iter()
        .find(|a| a.dir.canonicalize().is_ok_and(|p| p == current))?;
    if !me.measured {
        return None;
    }
    let mut best = me;
    for a in logins {
        if a.measured
            && a.remaining > best.remaining
            && (me.remaining == 0.
                || (a.remaining - me.remaining >= MIN_LEAD && assigned.get(&a.name).is_none()))
        {
            best = a;
        }
    }
    (best.name != me.name).then(|| best.name.clone())
}

impl Launcher {
    fn stamps(&self) -> Result<Value> {
        Ok(Value::Array(
            self.homes()?
                .into_iter()
                .map(|(name, path)| json!([name, label_key(&path)]))
                .collect(),
        ))
    }

    fn cached_usage(&self, path: &Path) -> Option<(Vec<Login>, u64)> {
        let data = read_json(path);
        let age = now().ok()?.checked_sub(data["checked"].as_u64()?)?;
        if age >= MAX_AGE {
            return None;
        }
        let rows = data["rows"].as_array()?;
        let keys = data["keys"].as_array()?;
        let homes = self.homes().ok()?;
        if rows.len() != homes.len() || keys.len() != homes.len() {
            return None;
        }
        let mut logins = Vec::new();
        for (((name, dir), row), key) in homes.into_iter().zip(rows).zip(keys) {
            let stamp = label_key(&dir);
            if *key != json!([name, stamp]) {
                return None;
            }
            // Rebuild paths and display labels locally. Never load a login
            // directory or any credentials from the usage cache.
            let info = if row["labelled"].as_bool()? {
                Login::cached_label(&self.cache.join("account-labels").join(&name), &stamp?)?
            } else {
                Login::default()
            };
            let remaining = match row.get("left")? {
                Value::Null => None,
                n => Some(n.as_f64().filter(|n| (0.0..=100.0).contains(n))?),
            };
            if row["name"] != name || (remaining.is_some() && info.email.is_empty()) {
                return None;
            }
            logins.push(Login {
                name,
                dir,
                status: row["status"].as_str()?.to_owned(),
                remaining: remaining.unwrap_or_default(),
                measured: remaining.is_some(),
                ..info
            });
        }
        if age >= 10 && !logins.iter().any(|a| a.measured) {
            return None;
        }
        label(&mut logins);
        Some((logins, age))
    }

    async fn fetch_usage(&self, path: &Path, query: Query) -> Result<Vec<Login>> {
        let keys = self.stamps()?;
        let logins = self.logins(query).await?;
        ensure!(keys == self.stamps()?, "Login changed during usage check");
        let rows: Vec<_> = logins
            .iter()
            .map(|a| {
                json!({
                    "name": a.name, "labelled": !a.email.is_empty(),
                    "status": a.status, "left": a.measured.then_some(a.remaining),
                })
            })
            .collect();
        // Overwrite obsolete capacity even if every login is now unavailable.
        save(
            path,
            &json!({"checked": now()?, "keys": keys, "rows": rows}),
        )?;
        Ok(logins)
    }

    pub(super) async fn usage_logins(&self, force: bool) -> Result<Vec<Login>> {
        let dir = self.cache.join("balance");
        let path = dir.join("usage.json");
        if !force && let Some((logins, age)) = self.cached_usage(&path) {
            if age >= REFRESH_AFTER {
                self.refresh_in_background();
            }
            return Ok(logins);
        }
        mkdir(&dir)?;
        let _lock = lock(&dir.join("refresh.lock"), true)?;
        // Another pane may have filled a cold cache while we waited.
        if !force && let Some((logins, _)) = self.cached_usage(&path) {
            return Ok(logins);
        }
        self.fetch_usage(&path, if force { Query::List } else { Query::Auto })
            .await
    }

    pub(super) async fn refresh_cache(&self) -> Result<()> {
        let dir = self.cache.join("balance");
        mkdir(&dir)?;
        if let Some(_lock) = lock(&dir.join("refresh.lock"), false)? {
            self.fetch_usage(&dir.join("usage.json"), Query::Auto)
                .await?;
        }
        Ok(())
    }

    pub(crate) fn refresh_in_background(&self) {
        // Reap only the short-lived shell. The worker must outlive exec and
        // must not keep a TUI pipe or the controlling terminal open.
        let _ = Command::new("/bin/sh")
            .args(["-c", r#""$0" accounts --refresh-cache &"#])
            .arg(self.dir.join("launcher"))
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub(super) async fn balance_target(&self, current: &Path) -> Result<Option<String>> {
        let current = current.canonicalize()?;
        let logins = self.usage_logins(false).await?;
        // Track leases separately so a post-switch refresh cannot send
        // all the other panes to the same account.
        let dir = self.cache.join("balance");
        let _lock = lock(&dir.join("assign.lock"), true)?;
        let path = dir.join("assigned.json");
        let now = now()?;
        let mut assigned = read_json(&path).as_object().cloned().unwrap_or_default();
        assigned.retain(|_, t| {
            t.as_u64()
                .and_then(|t| now.checked_sub(t))
                .is_some_and(|age| age < REFRESH_AFTER)
        });
        let mut assigned = Value::Object(assigned);
        let target = choose(&logins, &current, &assigned);
        if let Some(name) = &target {
            assigned[name] = json!(now);
            save(&path, &assigned)?;
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avoid_churn_and_distribute_panes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut logins =
            [("a", 80.), ("b", 82.), ("c", 90.), ("d", 81.)].map(|(name, remaining)| Login {
                name: name.into(),
                dir: tmp.path().join(name),
                remaining,
                measured: true,
                ..Login::default()
            });
        let me = logins[0].dir.clone();
        mkdir(&me)?;
        assert_eq!(choose(&logins, &me, &json!({})).as_deref(), Some("c"));
        assert_eq!(choose(&logins, &me, &json!({"c":1})).as_deref(), Some("b"));
        assert_eq!(choose(&logins, &me, &json!({"b":1,"c":1})), None);
        logins[0].remaining = 0.;
        assert_eq!(choose(&logins, &me, &json!({"c":1})).as_deref(), Some("c"));
        logins[0].measured = false;
        assert_eq!(choose(&logins, &me, &json!({})), None);
        Ok(())
    }
}
