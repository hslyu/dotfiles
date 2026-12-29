//! Account selection, shared history and switching live views.
use super::{Patch, Result};

pub(super) fn account_startup(p: &mut Patch) -> Result<()> {
    // Factor out upstream's terminal constructor so both paths paint exactly
    // once. Keep the same event stream, draft, paste state and submission intent.
    let name = "startup_orchestration.rs";
    let src = p.file(name)?.clone();
    let locate = |marker: &str, from: usize| p.locate(name, &src, marker, from);
    let start = locate("    let (initialized_terminal, terminal_restore_guard) =", 0)?;
    let size = locate("    // Snapshot the backend size", start)?;
    let unpack = locate("    let startup_presentation::StartupPresentation", size)?;
    let finish = locate("    screen.use_alt_screen =", unpack)?;
    let init = "    let mut startup_draft = startup_draft::StartupDraft::new(";
    let draft = locate(init, finish)?;
    let closing = "\n    )?;\n\n";
    let end = locate(closing, draft)? + closing.len();
    let session = locate("    let session_action = if cli.fork_picker", 0)?;
    let action = &src[session..locate("    // Local-daemon discovery", session)?];
    let constructor = src[finish..end].replace(init, "    startup_draft::StartupDraft::new(");
    let constructor = constructor.trim_end().trim_end_matches("?;");
    let layout = src[unpack..finish].replace("mut screen,", "screen,");
    p.change(
        name,
        &src[start..end],
        &(layout
            + r#"
    let mut startup_draft = match early_draft {
        Some(draft) => draft,
        None => open_draft(&cli, initial_screen, session_action, screen, &local_settings).await?,
    };
    let terminal_size_tags = crate::terminal_size_telemetry::tags(
        startup_draft.tui_mut().terminal.last_known_screen_size,
    );

"#),
    )?;
    p.change(name, action, "")?;
    p.before(
        name,
        "pub(super) async fn run_main_inner(",
        &[
            r#"async fn open_draft(
    cli: &Cli,
    initial_screen: startup_draft::StartupDraftInitialScreen,
    session_action: startup_draft::StartupDraftSessionAction,
    mut screen: startup_draft::StartupScreen,
    local_settings: &crate::local_settings::LocalSettings,
) -> std::io::Result<startup_draft::StartupDraft> {
"#,
            &src[start..size],
            constructor,
            "\n}\n",
        ]
        .concat(),
    )?;
    // Only local presentation settings are needed for editing. Resolve the
    // selected home before loading its policy, configuration or app server.
    let marker = "    let (sandbox_mode, approval_policy) = if cli.dangerously_bypass_approvals_and_sandbox {";
    // Only the account picker draws a preview. Wait for the accessibility
    // preference exactly once, keeping normal startup concurrent with discovery.
    edits! { p;
        change name, "        motion_ready,\n" =>
            r#"        if early_draft.is_some() {
            futures::future::Either::Left(std::future::ready(Ok(crate::system_motion::mode())))
        } else {
            futures::future::Either::Right(motion_ready)
        },
"#;
    }
    p.before(
        name,
        marker,
        &[
            action,
            r#"    let mut motion_ready = std::pin::pin!(motion_ready);

    let early_draft = if let Some(socket) = std::env::var_os("CODEX_INLINE_SELECT") {
        use tokio::io::AsyncReadExt;
        let stream = tokio::net::UnixStream::connect(socket).await?;
        let preview = startup_presentation::load(
            &cli,
            find_codex_home()?.as_path(),
            loader_overrides.clone(),
            cli.config_overrides.parse_overrides().map_err(std::io::Error::other)?,
            config_cwd_for_app_server_target(cli.cwd.as_deref(), &AppServerTarget::Embedded, false)?,
            motion_ready.as_mut(),
        ).await?;
        let initial = if cli.resume_picker || cli.fork_picker || cli.agents_overview {
            startup_draft::StartupDraftInitialScreen::SessionPicker
        } else {
            startup_draft::StartupDraftInitialScreen::Composer
        };
        let mut draft = open_draft(&cli, initial, session_action, preview.screen, &preview.local_settings).await?;
        let mut bytes = Vec::new();
        draft.run_until(stream.take(65536).read_to_end(&mut bytes)).await??;
        let response: Result<(String, Vec<String>), String> = serde_json::from_slice(&bytes)?;
        let (label, defaults) = response.map_err(std::io::Error::other)?;
        cli.config_overrides.raw_overrides.splice(0..0, defaults);
        draft.tui_mut().insert_history_lines(vec![format!("[codex] Account: {label}").into()]);
        Some(draft)
    } else {
        None
    };"#,
        ]
        .concat(),
    )?;
    Ok(())
}

pub(super) fn shared_history(p: &mut Patch) -> Result<()> {
    // Use the resolved SQLite root for rollout files and locks when opted in.
    edits! { p;
        change "../../core/src/rollout.rs", r#"impl codex_rollout::RolloutConfigView for Config {
    fn codex_home(&self) -> &std::path::Path {
        self.codex_home.as_path()
    }"# =>
            r#"impl Config {
    pub fn shared_history_home(&self) -> Option<&std::path::Path> {
        let history = self.sqlite_config().home();
        (std::env::var_os("CODEX_INLINE_HISTORY_HOME").as_deref() == Some(history.as_os_str()))
            .then_some(history)
    }

    pub fn history_home(&self) -> &std::path::Path {
        self.shared_history_home()
            .unwrap_or(self.codex_home.as_path())
    }
}

impl codex_rollout::RolloutConfigView for Config {
    fn codex_home(&self) -> &std::path::Path {
        self.history_home()
    }"#;
    }
    p.replace(
        "../../core/src/thread_store_builder.rs",
        "config.codex_home.to_path_buf()",
        "config.history_home().to_path_buf()",
        2,
    )?;
    let processor = "../../app-server/src/request_processors/thread_processor.rs";
    edits! { p;
        change processor, "                            &self.config.codex_home," =>
            "                            self.config.history_home(),";
    }
    // A background server for another login may predate the shared-root setting.
    let startup = "startup_orchestration.rs";
    edits! { p;
        before startup, "    let mut launch_loader_overrides = loader_overrides.clone();" =>
            r#"    if explicit_remote_endpoint.is_none()
        && !cli.cloud.enabled
        && std::env::var_os("CODEX_INLINE_HISTORY_HOME")
            .is_some_and(|history| history.as_os_str() != codex_home.as_os_str())
    {
        cli.no_daemon = true;
    }
"#;
    }
    // The saved-chat picker may span local logins. Leave the shared query
    // builder alone: parent deletion also uses it to enumerate children.
    let side = "app_server_session/side_chat_history.rs";
    let focus = "app/side_focus.rs";
    edits! { p;
        change focus, "        let codex_home = self.config.codex_home.clone();" =>
            r#"        let shared_history = self.config.shared_history_home().is_some();
        let codex_home = self.config.history_home().to_path_buf();"#;
        change focus, ".list_saved_side_chats(parent, codex_home.as_path())" =>
            ".list_saved_side_chats(parent, codex_home.as_path(), shared_history)";
        change side, r#"        codex_home: &Path,
    ) -> Result<Vec<SideChat>> {
        let Some(query) = self.attached_side_chat_query(parent).await? else {"# =>
            r#"        codex_home: &Path,
        shared_history: bool,
    ) -> Result<Vec<SideChat>> {
        let Some(mut query) = self.attached_side_chat_query(parent).await? else {"#;
        before side, "        let threads = self.list_attached_threads(query).await?;" =>
            "        query.current_account_only = !shared_history;";
    }
    // Only local picker requests opt out of account-scoped discovery.
    let picker = "resume_picker.rs";
    edits! { p;
        after picker, "    let uses_remote_workspace = app_server.session.uses_remote_workspace();" =>
            r#"    let show_all = show_all
        || (!app_server.uses_remote_filesystem
            && app_server.config.as_ref().is_some_and(|c| c.shared_history_home().is_some()));"#;
        change picker, "                    let params = thread_list_params(" =>
            "                    let mut params = thread_list_params(";
        before picker, "                    let page = tokio::select! {" =>
            r#"                    if !uses_remote_filesystem
                        && !app_server.uses_remote_workspace()
                        && config.as_ref().is_some_and(|config| config.shared_history_home().is_some())
                    {
                        params.current_account_only = false;
                    }"#;
        change "lib.rs", r#"        let response = app_server
            .discover_threads(latest_session_lookup_params(
                model_providers.clone(),
                cwd_filter,
                include_non_interactive,
                lookup_mode,
            ))
            .await;"# =>
            r#"        let mut params = latest_session_lookup_params(
            model_providers.clone(),
            cwd_filter,
            include_non_interactive,
            lookup_mode,
        );
        if !uses_remote_workspace && config.shared_history_home().is_some() {
            params.current_account_only = false;
        }
        let response = app_server.discover_threads(params).await;"#;
        change "lib.rs", r#"    } else if cli.resume_last {
        let filter_cwd = latest_session_cwd_filter("# =>
            r#"    } else if cli.resume_last {
        let show_all = cli.resume_show_all
            || (!uses_remote_workspace && config.shared_history_home().is_some());
        let filter_cwd = latest_session_cwd_filter("#;
        change "lib.rs", "            cli.resume_show_all,\n        );" => "            show_all,\n        );";
        change "lib.rs", r#"    Ok(named_session_lookup::lookup(
        app_server,
        config.codex_home.as_path(),"# =>
            r#"    Ok(named_session_lookup::lookup(
        app_server,
        config.history_home(),"#;
    }
    p.replace("app_server_session/rollout_history.rs", "config.codex_home.as_path()", "config.history_home()", 2)?;
    let exec_src = "../../exec/src/lib.rs";
    edits! { p;
        change exec_src, "                        current_account_only: true," =>
            "                        current_account_only: config.shared_history_home().is_none(),";
        change exec_src, "find_thread_meta_by_name_str(&config.codex_home," =>
            "find_thread_meta_by_name_str(config.history_home(),";
    }
    Ok(())
}

pub(super) fn account_switch(p: &mut Patch) -> Result<()> {
    edits! { p;
        after "app.rs", "mod exit_summary;" => "pub(crate) mod account_switch;";
        after "slash_command.rs", "    Status," => "    Accounts,";
        before "slash_command.rs", "            SlashCommand::Status =>" =>
            r#"            SlashCommand::Accounts => "check remaining usage and switch logins","#;
    }
    let status = "\n            | SlashCommand::Status\n";
    for name in ["slash_command.rs", "chatwidget/slash_dispatch.rs"] {
        p.change(name, status, &[status, "            | SlashCommand::Accounts\n"].concat())?;
    }
    edits! { p;
        before "slash_command.rs", "            SlashCommand::Voice => true," =>
            r#"            SlashCommand::Accounts => std::env::var_os("CODEX_INLINE_LAUNCHER").is_some(),"#;
        before "chatwidget/slash_dispatch.rs", "            SlashCommand::Status => {" =>
            "            SlashCommand::Accounts => self.app_event_tx.send(AppEvent::OpenAccounts),";
        before "chatwidget.rs", "    pub(crate) fn add_ps_output(&mut self) {" =>
            r#"    pub(crate) fn account_switch_busy(&self) -> bool {
        self.is_user_turn_pending_or_running() || self.has_unsent_input()
            || !self.unified_exec_processes.is_empty() || self.has_pending_protected_request()
    }
"#;
        before "chatwidget/turn_runtime.rs", r#"                self.notify(Notification::AgentTurnComplete {
                    response: notification_response,"# =>
            r#"                if std::env::var_os("CODEX_INLINE_BALANCE").is_some()
                    && let Some(id) = self.thread_id()
                {
                    self.app_event_tx.send(AppEvent::BalanceAfterTurn(id));
                }"#;
        before "tui.rs", "    pub(crate) rdrop_pending: usize," =>
            r#"    pub(crate) account_read_pending: bool,
    pub(crate) balance_checked: Option<std::time::Instant>,
    pub(crate) switch_account: Option<(String, String, bool)>,"#;
        before "tui.rs", "            rdrop_pending: 0," =>
            r#"            account_read_pending: false,
            balance_checked: (std::env::var("CODEX_INLINE_BALANCE").as_deref() == Ok("resumed"))
                .then(std::time::Instant::now),
            switch_account: None,"#;
        before "app_event.rs", "    OpenDaemonMenu," =>
            r#"    OpenAccounts,
    BalanceAfterTurn(ThreadId),
    BalanceReady(ThreadId, String, String),
    AccountsLoaded(Option<ThreadId>, Option<Vec<crate::app::account_switch::AccountRow>>),
    SwitchAccount(ThreadId, String, std::time::Instant),"#;
        before "app/event_dispatch.rs", "            AppEvent::OpenDaemonMenu => {" =>
            r#"            AppEvent::OpenAccounts => self.request_accounts(tui),
            AppEvent::BalanceAfterTurn(id) => self.balance_after_turn(tui, id),
            AppEvent::BalanceReady(id, turn, account) => {
                if self.chat_widget.last_turn_id() == Some(turn.as_str())
                    && self.ready_to_balance(tui, id)
                {
                    tui.switch_account = Some((account, id.to_string(), true));
                    return Ok(self.handle_exit_mode(app_server, ExitMode::ShutdownFirst).await);
                }
            }
            AppEvent::AccountsLoaded(id, rows) => self.show_accounts(tui, id, rows),
            AppEvent::SwitchAccount(id, account, checked) => {
                if let Some(reason) = self.switch_blocker(tui, Some(id)) {
                    self.chat_widget.add_warning_message(reason.into());
                } else if checked.elapsed() > Duration::from_secs(60) {
                    self.request_accounts(tui);
                } else {
                    tui.switch_account = Some((account, id.to_string(), false));
                    return Ok(self.handle_exit_mode(app_server, ExitMode::ShutdownFirst).await);
                }
            }"#;
        before "app.rs", "    pub exit_reason: ExitReason," =>
            "    pub switch_account: Option<(String, String, bool)>,";
        after "app/startup.rs", "        info.archive_warnings = archive_warnings;" =>
            "        info.switch_account = tui.switch_account.take();";
        before "../../cli/src/main.rs", "    let update_action = exit_info.update_action;" =>
            r#"    #[cfg(unix)]
    if !is_fatal && let Some((account, id, automatic)) = &exit_info.switch_account {
        use std::os::unix::process::CommandExt;
        let launcher = std::env::var_os("CODEX_INLINE_LAUNCHER")
            .ok_or_else(|| anyhow::anyhow!("Missing Codex launcher. Resume chat {id}."))?;
        eprintln!("Resuming {id} with {account}…");
        let mut next = std::process::Command::new(launcher);
        if *automatic {
            next.env("CODEX_INLINE_REBALANCE_TO", account);
        }
        let error = next
            .args(["--account", account, "resume", "--no-daemon", id])
            .exec();
        anyhow::bail!("Could not switch accounts. Run codex resume {id}. {error}");
    }"#;
    }
    Ok(())
}
