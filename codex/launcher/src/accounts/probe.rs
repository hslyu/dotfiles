//! Fetch each login's identity and live quota. Only display labels may come from disk.
use super::{Launcher, Login, Query, label, save};
use crate::{
    read_json,
    server::{Server, account_queries, display_time},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path, process::Stdio, time::Duration};
use tokio::time::timeout;

// Detect replaced logins and changed provider settings without opening credentials.
pub(super) fn label_key(home: &Path) -> Option<Value> {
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

fn codex_limits(report: &Value) -> &Value {
    report["rateLimitsByLimitId"]
        .get("codex")
        .filter(|v| !v.is_null())
        .unwrap_or(&report["rateLimits"])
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
    pub(super) fn cached_label(path: &Path, key: &Value) -> Option<Self> {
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

    pub(super) fn usage(&mut self, report: &Value, query: Query) {
        let limits = codex_limits(report);
        let allowed = report["ordinaryUsageAllowed"].as_bool();
        let reason = &limits["rateLimitReachedType"];
        let limited = !reason.is_null() && reason != "" && reason != false;
        let mut details = Vec::new();
        let mut remaining: Option<f64> = None;
        for w in [&limits["primary"], &limits["secondary"]] {
            if w.is_null() {
                continue;
            }
            let Some(used) = w["usedPercent"].as_f64().filter(|n| *n >= 0.) else {
                remaining = None;
                details.clear();
                break;
            };
            let left = (100. - used).max(0.);
            remaining = Some(remaining.unwrap_or(100.).min(left));
            if matches!(query, Query::List | Query::Auto) {
                details.push(window(w, left));
            }
        }
        // Credits and their spending cap are independent of included usage.
        self.measured = allowed.is_some()
            && remaining.is_some()
            && matches!(limits["limitId"].as_str(), None | Some("" | "codex"));
        self.remaining = if self.measured && allowed == Some(true) && !limited {
            remaining.unwrap_or_default()
        } else {
            0.
        };
        if !matches!(query, Query::List | Query::Auto) {
            return;
        }
        if remaining.is_none() {
            details.push("usage unavailable".into());
        } else if limited || allowed == Some(false) {
            details.push("usage limited".into());
        } else if allowed.is_none() {
            details.push("usage unconfirmed".into());
        }
        if limits["spendControlReached"] == true {
            details.push("spending limit reached".into());
            if self.remaining > 0. {
                details.push("included usage available".into());
            }
        }
        let plan = limits["planType"].as_str().unwrap_or(&self.plan);
        self.status = format!("signed in ({plan})\t{}", details.join(", "));
    }

    pub(super) async fn read(server: &mut Server, query: Query) -> Result<Self> {
        let data = server
            .request("account/read", json!({"refreshToken":false}))
            .await?;
        let account = &data["account"];
        let mut login = Self::default();
        match account["type"].as_str() {
            None => login.status = "signed out".into(),
            Some("chatgpt") => {
                login.email = account["email"].as_str().unwrap_or_default().to_lowercase();
                login.plan = account["planType"].as_str().unwrap_or("ChatGPT").into();
                if query == Query::Identity {
                    let (user, workspace) = data["userId"]
                        .as_str()
                        .zip(data["workspaceRouting"]["chatgptAccountId"].as_str())
                        .filter(|(u, w)| !u.is_empty() && !w.is_empty())
                        .context("로그인한 사용자와 워크스페이스를 확인할 수 없습니다.")?;
                    login.key = Some((user.into(), workspace.into()));
                }
            }
            Some(kind) => login.status = format!("signed in ({kind})"),
        }
        Ok(login)
    }
}

impl Launcher {
    async fn probe(&self, name: &str, dir: &Path, query: Query) -> Result<Login> {
        let experimental = matches!(query, Query::Identity | Query::Apps | Query::AutoWithApps);
        self.rpc(dir, experimental, async |server| {
            if matches!(query, Query::Email | Query::Identity) {
                return Login::read(server, query).await;
            }
            let path = self.cache.join("account-labels").join(name);
            let key = label_key(dir);
            let cached = key
                .as_ref()
                .filter(|_| matches!(query, Query::Auto | Query::AutoWithApps))
                .and_then(|key| Login::cached_label(&path, key));
            let cache_hit = cached.is_some();
            let mut login = match cached {
                Some(login) => login,
                None => Login::read(server, query).await?,
            };
            if !login.status.is_empty() {
                let _ = fs::remove_file(path);
                return Ok(login);
            }

            // Listing apps needs no quota. Selection always checks live usage first.
            let mut save_label = !cache_hit;
            if query != Query::Apps {
                let report = server
                    .request(
                        "account/rateLimits/read",
                        json!({"excludeResetCreditDetails":true}),
                    )
                    .await
                    .unwrap_or_default();
                let plan = codex_limits(&report)["planType"].as_str();
                if cache_hit && plan.is_some_and(|p| p != login.plan) {
                    login = Login::read(server, query).await?;
                    save_label = true;
                }
                if login.status.is_empty() {
                    login.usage(&report, query);
                }
            }
            if query == Query::Apps || (query == Query::AutoWithApps && login.remaining > 0.) {
                // A cached plugin directory can survive disconnects or workspace changes.
                let snapshot = server
                    .request("app/installed", json!({"forceRefresh":true}))
                    .await?;
                let mut apps: Vec<_> = snapshot["apps"]
                    .as_array()
                    .context("Missing app list")?
                    .iter()
                    .filter(|app| app["enabled"] == true && app["callable"] == true)
                    .filter_map(|app| app["runtimeName"].as_str())
                    .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                    .map(str::to_owned)
                    .collect();
                apps.sort();
                apps.dedup();
                login.apps = Some(apps);
            }
            // Never select a new login using the previous login's allowance.
            ensure!(label_key(dir) == key, "Login changed during account check");
            if save_label
                && let Some(key) = key
                && !login.email.is_empty()
            {
                let _ = login.save_label(&path, &key);
            }
            Ok(login)
        })
        .await
    }

    pub(super) async fn logins(&self, query: Query) -> Result<Vec<Login>> {
        let probes = self.homes()?.into_iter().map(|(name, dir)| async move {
            let mut info = self.probe(&name, &dir, query).await.unwrap_or_default();
            // A failed live probe may still be signed in. Only the listing needs this fallback.
            if matches!(query, Query::List | Query::Auto) && info.status.is_empty() {
                let mut cmd = self.for_account(&dir);
                cmd.args(["login", "status"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let status = timeout(Duration::from_secs(5), cmd.status()).await;
                info.status = if matches!(status, Ok(Ok(s)) if s.success()) {
                    "signed in\tusage unavailable"
                } else {
                    "status unavailable"
                }
                .into();
            }
            Login { name, dir, ..info }
        });
        let mut logins = account_queries(probes).await;
        label(&mut logins);
        Ok(logins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
