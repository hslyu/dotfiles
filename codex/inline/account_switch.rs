//! Read live usage through the managed launcher. Only a clean TUI exit may hand
//! a saved local thread to a different login. No live auth state is mutated.
use super::*;
use crate::app_server_session::SideChatStorage;
use crate::bottom_pane::{SelectionItem, SelectionViewParams};
use std::process::Stdio;

#[derive(Debug, serde::Deserialize)]
pub(crate) struct AccountRow {
    name: String,
    label: String,
    status: String,
    current: bool,
    remaining: f64,
}

impl AccountRow {
    fn display(&self) -> String {
        let (plan, usage) = self.status.split_once('\t').unwrap_or((&self.status, ""));
        let short = usage
            .split(", ")
            .map(|s| s.split(" (reset ").next().unwrap_or(s))
            .collect::<Vec<_>>()
            .join(" · ");
        let detail = if short.is_empty() { plan } else { &short };
        format!("{}   {detail}", self.name)
    }
}

async fn load_accounts() -> Option<Vec<AccountRow>> {
    let mut cmd = tokio::process::Command::new(std::env::var_os("CODEX_INLINE_LAUNCHER")?);
    cmd.args(["accounts", "--json"])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(25), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let rows: Vec<AccountRow> = serde_json::from_slice(&out.stdout).ok()?;
    (rows.iter().filter(|a| a.current).count() == 1).then_some(rows)
}

impl App {
    pub(super) fn ready_to_balance(&mut self, tui: &tui::Tui, id: ThreadId) -> bool {
        !tui.account_read_pending
            && self.overlay.is_none()
            && self.chat_widget.no_modal_or_popup_active()
            && !self.chat_widget.has_active_view()
            && self.switch_blocker(tui, Some(id)).is_none()
    }

    // Trigger only on a live final answer. Do not poll unused panes or switch
    // during replay. Recheck the turn and all drafts when the probe returns.
    pub(super) fn balance_after_turn(&mut self, tui: &mut tui::Tui, id: ThreadId) {
        if tui
            .balance_checked
            .is_some_and(|at| at.elapsed() < Duration::from_secs(120))
            || !self.ready_to_balance(tui, id)
        {
            return;
        }
        let Some(launcher) = std::env::var_os("CODEX_INLINE_LAUNCHER") else {
            return;
        };
        let Some(turn) = self.chat_widget.last_turn_id().map(str::to_owned) else {
            return;
        };
        tui.balance_checked = Some(std::time::Instant::now());
        let tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let mut cmd = tokio::process::Command::new(launcher);
            cmd.args(["accounts", "--balance"])
                .stdin(Stdio::null())
                .kill_on_drop(true);
            let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(20), cmd.output()).await
            else {
                return;
            };
            if output.status.success()
                && let Ok(account) = String::from_utf8(output.stdout)
                && !account.trim().is_empty()
            {
                tx.send(AppEvent::BalanceReady(id, turn, account.trim().to_owned()));
            }
        });
    }

    pub(super) fn request_accounts(&mut self, tui: &mut tui::Tui) {
        if tui.account_read_pending {
            return;
        }
        if self.config.shared_history_home().is_none()
            || !matches!(
                self.app_server_target,
                AppServerTarget::Embedded | AppServerTarget::LocalDaemon { .. }
            )
        {
            self.chat_widget
                .add_warning_message("Account switching needs local shared history.".into());
            return;
        }
        tui.account_read_pending = true;
        let thread = self.current_displayed_thread_id();
        let tx = self.app_event_tx.clone();
        self.chat_widget
            .add_info_message("Checking account usage…".into(), None);
        tokio::spawn(async move {
            tx.send(AppEvent::AccountsLoaded(thread, load_accounts().await));
        });
    }

    pub(super) fn switch_blocker(
        &mut self,
        tui: &tui::Tui,
        id: Option<ThreadId>,
    ) -> Option<&'static str> {
        if id.is_none()
            || self.current_displayed_thread_id() != id
            || self.chat_widget.thread_id() != id
            || self.root_thread_id() != id
            || self.reconnect.offline
            || self.chat_widget.is_read_only_view()
            || self.config.shared_history_home().is_none()
            || !matches!(
                self.app_server_target,
                AppServerTarget::Embedded | AppServerTarget::LocalDaemon { .. }
            )
            || !self.chat_widget.rollout_path().is_some_and(|p| p.is_file())
        {
            return Some("Switch from a saved local main chat.");
        }
        if self
            .threads
            .side_threads
            .values()
            .any(|s| s.storage == SideChatStorage::Temporary)
        {
            return Some("Close temporary side chats before switching.");
        }
        if tui.rdrop_pending > 0
            || self.pending_right_click_paste.is_some()
            || self.voice_owner_thread_id().is_some()
            || self
                .thread_views
                .iter_mut()
                .any(|(_, v)| v.chat_widget.account_switch_busy())
            || self.threads.thread_event_channels.values().any(|channel| {
                channel.store.try_lock().map_or(true, |store| {
                    store.active_turn_id().is_some()
                        || store
                            .input_state
                            .as_ref()
                            .is_some_and(|state| state.has_unsent_input())
                })
            })
        {
            return Some("Finish active work and clear unsent drafts before switching.");
        }
        None
    }

    pub(super) fn show_accounts(
        &mut self,
        tui: &mut tui::Tui,
        id: Option<ThreadId>,
        rows: Option<Vec<AccountRow>>,
    ) {
        tui.account_read_pending = false;
        if self.current_displayed_thread_id() != id
            || !self.chat_widget.no_modal_or_popup_active()
            || !self.chat_widget.composer_is_empty()
            || self.overlay.is_some()
        {
            return;
        }
        let Some(mut rows) = rows else {
            self.chat_widget
                .add_warning_message("Could not verify account usage. Try /accounts again.".into());
            return;
        };
        rows.sort_by(|a, b| {
            b.current
                .cmp(&a.current)
                .then_with(|| b.remaining.total_cmp(&a.remaining))
        });
        let blocked = self.switch_blocker(tui, id);
        let checked = std::time::Instant::now();
        let items = rows
            .into_iter()
            .map(|row| {
                let name = row.display();
                let selector = row.name;
                let disabled = blocked.is_some() || row.remaining <= 0.0 || row.current;
                SelectionItem {
                    name,
                    description: Some(row.label),
                    is_current: row.current,
                    is_disabled: disabled,
                    disabled_reason: (!row.current && row.remaining <= 0.0)
                        .then(|| "No verified capacity".into()),
                    footer_hint: Some(row.status.replace('\t', "  ").into()),
                    require_explicit_confirmation: true,
                    dismiss_on_select: true,
                    actions: vec![Box::new(move |tx| {
                        if !disabled && let Some(id) = id {
                            tx.send(AppEvent::SwitchAccount(id, selector.clone(), checked));
                        }
                    })],
                    ..Default::default()
                }
            })
            .collect();
        self.chat_widget.show_selection_view(SelectionViewParams {
            title: Some("Accounts · remaining usage".into()),
            subtitle: Some(
                blocked
                    .unwrap_or(
                        "Enter resumes this chat under the selected login. App access may change.",
                    )
                    .into(),
            ),
            items,
            ..SelectionViewParams::picker()
        });
    }
}
