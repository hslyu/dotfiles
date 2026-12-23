use super::*;

fn fixture(home: &Path) -> Result<Launcher> {
    use std::os::unix::fs::PermissionsExt;
    let launcher = Launcher {
        home: home.into(),
        root: home.join(".codex"),
        cache: home.join("cache"),
        native: home.join("fixture"),
        dir: home.join(".local/share/codex-inline"),
        ..Launcher::new()?
    };
    fs::write(
        &launcher.native,
        r#"#!/bin/sh
cd "$CODEX_HOME" || exit 1
test ! -e offline || exit 1
plan=sci
used=100
if test -f plan; then read -r plan < plan; fi
if test -f used; then read -r used < used; fi
echo start >> calls
read -r init
echo '{"id":1,"result":{}}'
read -r initialized
id=1
while read -r request; do
    id=$((id + 1))
    case "$request" in
        *app/installed*)
            echo apps >> calls
            test -f apps || exit 1
            read -r apps < apps
            echo '{"id":'$id',"result":{"apps":'$apps'}}' ;;
        *account/read*)
            echo account >> calls
            echo '{"id":'$id',"result":{"account":{"type":"chatgpt","email":"'$plan'@example.org","planType":"'$plan'"}}}' ;;
        *account/rateLimits/read*)
            echo usage >> calls
            echo '{"id":'$id',"result":{"ordinaryUsageAllowed":true,"rateLimits":{"planType":"'$plan'","primary":{"usedPercent":'$used'}}}}' ;;
    esac
done
"#,
    )?;
    fs::set_permissions(&launcher.native, fs::Permissions::from_mode(0o700))?;
    Ok(launcher)
}

#[tokio::test]
async fn background_balance_shares_one_read_and_rechecks_changed_logins() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    let first = launcher.root.join("accounts/alpha");
    let next = launcher.root.join("accounts/beta");
    for (dir, used) in [(&first, 10), (&next, 12), (&launcher.root, 30)] {
        mkdir(dir)?;
        fs::write(dir.join("auth.json"), "fixture")?;
        fs::write(dir.join("used"), format!("{used}\n"))?;
    }
    let alias = tmp.path().join("deferred");
    symlink(&launcher.root, &alias)?;
    assert_eq!(
        launcher.balance_target(&alias).await?.as_deref(),
        Some("alpha")
    );
    assert_eq!(
        launcher.balance_target(&alias).await?.as_deref(),
        Some("beta")
    );
    assert_eq!(launcher.balance_target(&alias).await?, None);
    let calls = || {
        fs::read_to_string(first.join("calls"))
            .unwrap()
            .lines()
            .filter(|line| *line == "usage")
            .count()
    };
    assert_eq!(calls(), 1);
    let leases = launcher.cache.join("balance/assigned.json");
    // A refresh must not release the other panes' recent targets.
    launcher.refresh_cache().await?;
    assert_eq!(launcher.balance_target(&alias).await?, None);
    save(&leases, &json!({"beta":0}))?;
    fs::write(first.join("auth.json"), "replacement")?;
    fs::write(first.join("used"), "31\n")?;
    assert_eq!(
        launcher.balance_target(&alias).await?.as_deref(),
        Some("beta")
    );
    assert_eq!(calls(), 3);
    let path = launcher.cache.join("balance/usage.json");
    let mut data = read_json(&path);
    data["checked"] = json!(0);
    save(&path, &data)?;
    fs::write(next.join("used"), "29\n")?;
    assert_eq!(launcher.balance_target(&alias).await?, None);
    assert_eq!(calls(), 4);
    Ok(())
}

#[tokio::test]
async fn startup_reuses_usage_until_refresh_and_preserves_preference_order() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    let first = launcher.root.join("accounts/alpha");
    let last = launcher.root.join("accounts/beta");
    for dir in [&first, &last] {
        mkdir(dir)?;
        fs::write(dir.join("auth.json"), "fixture")?;
    }
    assert_eq!(launcher.preview(), Some(first.clone()));
    fs::write(launcher.root.join("auth.json"), "fixture")?;
    fs::write(first.join("used"), "75\n")?;
    fs::write(last.join("used"), "4\n")?;
    assert_eq!(launcher.best_account().await?.0, last);
    fs::write(last.join("offline"), "")?;
    assert_eq!(launcher.best_account().await?.0, last);
    assert_eq!(
        fs::read_to_string(first.join("calls"))?,
        "start\naccount\nusage\n"
    );
    launcher.usage_logins(true).await?;
    assert_eq!(launcher.best_account().await?.0, first);
    fs::remove_file(last.join("offline"))?;
    for (alpha, beta, expected) in [(2, 4, &first), (2, 2, &first), (100, 2, &last)] {
        fs::write(first.join("used"), format!("{alpha}\n"))?;
        fs::write(last.join("used"), format!("{beta}\n"))?;
        launcher.refresh_cache().await?;
        assert_eq!(launcher.best_account().await?.0, *expected);
    }
    fs::write(last.join("used"), "100\n")?;
    launcher.refresh_cache().await?;
    assert!(launcher.best_account().await.is_err());
    // Ties with the primary login favor it, regardless of completion order.
    fs::write(launcher.root.join("used"), "35\n")?;
    fs::write(last.join("used"), "35\n")?;
    launcher.refresh_cache().await?;
    assert_eq!(launcher.best_account().await?.0, launcher.root);
    fs::write(first.join(".env"), "")?;
    assert!(launcher.preview().is_none());
    Ok(())
}

#[tokio::test]
async fn invalid_usage_never_grants_capacity_or_selects_a_cached_path() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    mkdir(&launcher.root)?;
    fs::write(launcher.root.join("auth.json"), "private login")?;
    fs::write(launcher.root.join("used"), "30\n")?;
    launcher.best_account().await?;
    let path = launcher.cache.join("balance/usage.json");
    assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    let mut snapshot = read_json(&path);
    assert!(!snapshot.to_string().contains("private login"));
    assert!(!snapshot.to_string().contains("@example.org"));
    snapshot["rows"][0]["left"] = json!(150);
    save(&path, &snapshot)?;
    assert_eq!(launcher.usage_logins(false).await?[0].remaining, 70.);
    fs::write(launcher.root.join("config.toml"), "# new settings")?;
    fs::write(launcher.root.join("used"), "45\n")?;
    assert_eq!(launcher.usage_logins(false).await?[0].remaining, 55.);
    fs::write(launcher.root.join("offline"), "")?;
    launcher.usage_logins(true).await?;
    assert!(launcher.best_account().await.is_err());
    Ok(())
}

#[tokio::test]
async fn app_selection_requires_live_tools_and_remaining_usage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    let first = &launcher.root;
    let second = first.join("accounts/beta");
    for dir in [first, &second] {
        mkdir(dir)?;
        fs::write(dir.join("auth.json"), "fixture")?;
    }
    fs::write(first.join("used"), "1\n")?;
    fs::write(second.join("used"), "25\n")?;
    let gmail = json!({"runtimeName":"Gmail","enabled":true,"callable":true});
    let drive = json!({"runtimeName":"Google Drive","enabled":true,"callable":true});
    save(
        &first.join("apps"),
        &json!([
            {"runtimeName":"Gmail","enabled":true,"callable":false},
            {"runtimeName":"Gmail","enabled":false,"callable":true},
            drive
        ]),
    )?;
    save(&second.join("apps"), &json!([gmail, drive]))?;
    assert_eq!(launcher.best_account().await?.0, *first);
    assert!(!fs::read_to_string(first.join("calls"))?.contains("apps"));
    assert_eq!(
        launcher.best_with_apps(&["gmail", "Google Drive"]).await?.0,
        second
    );
    save(&first.join("apps"), &json!([gmail]))?;
    assert_eq!(launcher.best_with_apps(&["GMail"]).await?.0, *first);
    assert_eq!(
        launcher.best_with_apps(&["gmail", "google drive"]).await?.0,
        second
    );
    fs::remove_file(first.join("apps"))?;
    fs::write(second.join("used"), "100\n")?;
    fs::remove_file(second.join("calls"))?;
    assert!(launcher.best_with_apps(&["gmail"]).await.is_err());
    assert_eq!(fs::read_to_string(second.join("calls"))?, "start\nusage\n");
    fs::remove_file(second.join("calls"))?;
    assert_eq!(
        launcher.logins(Query::Apps).await?[1]
            .apps
            .as_ref()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fs::read_to_string(second.join("calls"))?,
        "start\naccount\napps\n"
    );
    Ok(())
}

#[tokio::test]
async fn plan_change_refreshes_the_label_without_a_second_server() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    mkdir(&launcher.root)?;
    fs::write(launcher.root.join("auth.json"), "fixture")?;
    fs::write(launcher.root.join("used"), "3\n")?;
    for plan in ["sci", "edu", "edu"] {
        fs::write(launcher.root.join("plan"), format!("{plan}\n"))?;
        launcher.refresh_cache().await?;
        assert_eq!(
            launcher.best_account().await?.1,
            format!("{plan}@example.org")
        );
    }
    assert_eq!(
        fs::read_to_string(launcher.root.join("calls"))?,
        "start\naccount\nusage\nstart\nusage\naccount\nstart\nusage\n"
    );
    Ok(())
}

#[test]
fn credits_alone_never_qualify_for_automatic_selection() {
    for allowed in [json!(true), json!(false), Value::Null] {
        for used in [100, 0] {
            let report = json!({"ordinaryUsageAllowed":allowed,"rateLimits":{
                "credits":{"hasCredits":true,"unlimited":true},
                "primary":{"usedPercent":used}
            }});
            let mut login = Login::default();
            login.usage(&report, Query::Auto);
            assert_eq!(login.remaining > 0., allowed == true && used == 0);
            assert!(!login.status.is_empty());
        }
    }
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
fn spending_cap_does_not_block_confirmed_included_usage() {
    let mut login = Login::default();
    let mut report = json!({"ordinaryUsageAllowed":true, "rateLimits":{"primary":{"usedPercent":0}}, "rateLimitsByLimitId":{"codex":{
        "limitId":"codex", "planType":"edu", "spendControlReached":true,
        "primary":{"usedPercent":1}, "secondary":{"usedPercent":49}
    }}});
    login.usage(&report, Query::Auto);
    assert_eq!(login.remaining, 51.);
    login.usage(&report, Query::List);
    assert_eq!(login.remaining, 51.);
    assert!(login.status.contains("included usage available"));
    for allowed in [json!(false), Value::Null] {
        report["ordinaryUsageAllowed"] = allowed;
        login.usage(&report, Query::List);
        assert_eq!(login.remaining, 0.);
        assert!(!login.status.contains("included usage available"));
    }
}

#[test]
fn usage_needs_server_confirmation_and_all_windows() {
    let mut login = Login::default();
    let mut report = json!({"ordinaryUsageAllowed":true, "rateLimits":{
        "limitId":"codex", "primary":{"usedPercent":10}, "secondary":{"usedPercent":85}
    }});
    login.usage(&report, Query::List);
    assert_eq!(login.remaining, 15.);
    for change in [
        json!({"secondary":{}}),
        json!({"primary":{"usedPercent":100}}),
        json!({"rateLimitReachedType":"weekly"}),
        json!({"limitId":"other"}),
    ] {
        let mut modified = report.clone();
        modified["rateLimits"]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        login.usage(&modified, Query::Auto);
        assert_eq!(login.remaining, 0.);
    }
    report["ordinaryUsageAllowed"] = Value::Null;
    login.usage(&report, Query::List);
    assert_eq!(login.remaining, 0.);
}

#[test]
fn managed_names_are_single_path_components() -> Result<()> {
    for name in [
        "",
        "../other",
        "/home",
        ".login-a",
        "A",
        "name with spaces",
        "auto",
        "update",
        "native",
        "backups",
        "last.json",
    ] {
        assert!(!valid(name));
    }
    let login = Login {
        plan: "sci".into(),
        email: "isa.kim@example.org".into(),
        ..Login::default()
    };
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    assert_eq!(launcher.new_name(&login), "isa.kim");
    mkdir(&launcher.root.join("accounts/isa.kim"))?;
    assert_eq!(launcher.new_name(&login), "isa.kim-sci");
    symlink("missing", tmp.path().join(".codex-isa.kim-sci"))?;
    assert_eq!(launcher.new_name(&login), "isa.kim-sci-2");
    Ok(())
}

#[tokio::test]
async fn shortcuts_share_one_launcher_and_pin_the_selected_home() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let launcher = fixture(home)?;
    mkdir(&launcher.dir)?;
    mkdir(&home.join(".local/bin"))?;
    fs::write(launcher.dir.join("launcher"), "fixture")?;
    save(
        &launcher.root.join("accounts/.default"),
        &json!("isa.kim-edu"),
    )?;
    mkdir(&launcher.root.join("accounts/isa.kim-sci"))?;
    assert_eq!(launcher.homes()?.len(), 2);
    for _ in 0..2 {
        launcher.accounts(&["link"]).await?;
        for (name, dir) in launcher.homes()? {
            assert_eq!(launcher.select(&name, &[]).await?, dir);
            assert_eq!(
                home.join(format!(".codex-{name}")).canonicalize()?,
                dir.canonicalize()?
            );
            assert_eq!(
                launcher.shortcut(&name).canonicalize()?,
                launcher.dir.join("launcher").canonicalize()?
            );
        }
    }
    assert_eq!(launcher.select("default", &[]).await?, launcher.root);
    fs::write(launcher.shortcut("occupied"), "user file")?;
    assert!(launcher.link_account("occupied", &launcher.root).is_err());
    assert!(!home.join(".codex-occupied").is_symlink());
    assert!(launcher.select("occupied", &["login"]).await.is_err());
    assert!(!launcher.root.join("accounts/occupied").exists());
    assert_eq!(
        fs::read_to_string(launcher.shortcut("occupied"))?,
        "user file"
    );
    Ok(())
}

#[tokio::test]
async fn settings_are_live_across_existing_and_new_accounts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let launcher = fixture(tmp.path())?;
    mkdir(&launcher.dir)?;
    mkdir(&launcher.home.join(".local/bin"))?;
    let old = launcher.root.join("accounts/existing");
    mkdir(&old.join("rules"))?;
    fs::write(old.join("rules/default.rules"), "saved rule")?;
    fs::write(old.join("config.toml"), "old = true")?;
    fs::write(old.join("auth.json"), "private")?;
    fs::write(old.join(".env"), "private")?;
    let primary = launcher.root.join("config.toml");
    let target = tmp.path().join("dotfiles.toml");
    fs::write(&target, "model = 'first'")?;
    symlink(&target, &primary)?;
    for _ in 0..2 {
        launcher.accounts(&["link"]).await?;
    }
    let backups =
        fs::read_dir(tmp.path().join(".codex-backups"))?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(backups.len(), 1);
    let saved = backups[0].path();
    assert_eq!(fs::read_to_string(saved.join("config.toml"))?, "old = true");
    assert_eq!(
        fs::read_to_string(saved.join("rules/default.rules"))?,
        "saved rule"
    );
    fs::write(
        launcher.root.join("lab.config.toml"),
        "service_tier = 'default'",
    )?;
    launcher.accounts(&["link"]).await?;
    let new = launcher.select("new", &["login", "--device-auth"]).await?;
    assert_eq!(
        fs::read_to_string(new.join("config.toml"))?,
        "model = 'first'"
    );
    fs::write(new.join("config.toml"), "model = 'second'")?;
    assert_eq!(fs::read_to_string(&primary)?, "model = 'second'");
    fs::write(new.join("AGENTS.md"), "shared")?;
    fs::write(new.join("rules/default.rules"), "rule")?;
    mkdir(&launcher.root.join("skills/overleaf"))?;
    fs::write(launcher.root.join("skills/overleaf/SKILL.md"), "shared")?;
    assert_eq!(
        fs::read_to_string(new.join("skills/overleaf/SKILL.md"))?,
        "shared"
    );
    assert!(!new.join("plugins").is_symlink());
    assert!(!old.join("plugins").is_symlink());
    fs::write(new.join("skills/test"), "skill")?;
    for file in [
        "config.toml",
        "AGENTS.md",
        "rules/default.rules",
        "lab.config.toml",
        "skills/test",
    ] {
        assert_eq!(
            old.join(file).canonicalize()?,
            launcher.root.join(file).canonicalize()?
        );
    }
    for file in ["auth.json", ".env"] {
        assert_eq!(fs::read_to_string(old.join(file))?, "private");
        assert!(!new.join(file).is_symlink() && !new.join(file).exists());
    }
    // The add flow prepares a temporary home before device login, then renames it.
    let tmp_login = tempfile::tempdir_in(launcher.root.join("accounts"))?;
    launcher.share_settings(tmp_login.path())?;
    let added = launcher.root.join("accounts/added");
    fs::rename(tmp_login.path(), &added)?;
    launcher.link_account("added", &added)?;
    assert_eq!(
        fs::read_to_string(added.join("config.toml"))?,
        "model = 'second'"
    );
    Ok(())
}
