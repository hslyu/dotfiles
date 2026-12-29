// Open a terminal-host file using the user's existing reverse SSH helper.

#[derive(PartialEq, Eq)]
pub(crate) struct RopenPress {
    backend: crate::backend_id::BackendId,
    source: ThreadId,
    base: Option<PathUri>,
    link: FileLink,
    point: Position,
}

impl App {
    pub(super) fn handle_ropen_mouse(
        &mut self,
        tui: &mut tui::Tui,
        server: &AppServerSession,
        event: &TuiEvent,
    ) -> bool {
        if !self.document_preview_available(tui, server)
            || !self.chat_widget.no_modal_or_popup_active()
        {
            tui.link_hover.ropen_press = None;
            return false;
        }
        let TuiEvent::Mouse(mouse) = event else {
            if matches!(event, TuiEvent::FocusLost | TuiEvent::Resize(_) | TuiEvent::Resume) {
                tui.link_hover.ropen_press = None;
            }
            return false;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                tui.link_hover.ropen_press = None;
                if mouse.modifiers != KeyModifiers::ALT {
                    return false;
                }
                let press = self.ropen_target(server, *mouse);
                let found = press.is_some();
                tui.link_hover.ropen_press = press;
                found
            }
            MouseEventKind::Drag(MouseButton::Left) => tui.link_hover.ropen_press.take().is_some(),
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(press) = tui.link_hover.ropen_press.take() else {
                    return false;
                };
                if self.ropen_target(server, *mouse).as_ref() == Some(&press) {
                    self.open_with_ropen(server, press);
                }
                true
            }
            _ => false,
        }
    }

    fn ropen_target(
        &self,
        server: &AppServerSession,
        mouse: crossterm::event::MouseEvent,
    ) -> Option<RopenPress> {
        let point = Position::new(mouse.column, mouse.row);
        let crate::terminal_hyperlinks::ReaderLink::Document(link) =
            self.transcript_link_at(crossterm::event::MouseEvent {
                modifiers: KeyModifiers::NONE,
                ..mouse
            })?
        else {
            return None;
        };
        let (source, base) =
            if self.conversation_frame.panel_area().is_some_and(|area| area.contains(point)) {
                let pane = self.sidebar()?;
                let SidebarContent::Document(id) = pane.visible_content()? else {
                    return None;
                };
                let doc = pane.documents.get(&id)?;
                let DocumentSource::File { thread, .. } = doc.source else {
                    return None;
                };
                (thread, Some(doc.path.parent()?))
            } else if let Some(panes) = self.conversation_frame.side_pane()
                && panes.passive.contains(point)
            {
                (panes.passive_thread, None)
            } else {
                if self.transcript_view.is_select_mode() {
                    return None;
                }
                (self.current_displayed_thread_id()?, None)
            };
        Some(RopenPress { source, base, link, point, backend: server.backend_id() })
    }

    fn open_with_ropen(&mut self, server: &AppServerSession, press: RopenPress) {
        if matches!(
            &self.app_server_target,
            crate::AppServerTarget::Remote {
                endpoint: codex_app_server_client::RemoteAppServerEndpoint::WebSocket { .. },
            }
        ) {
            self.chat_widget.add_error_message(
                "ropen needs the file on the host running the terminal UI.".into(),
            );
            return;
        }
        let resolver = server.file_system();
        let tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let result: Result<()> = async {
                let path = if let Some(base) = press.base {
                    LegacyAppPathString::from_string(press.link.path)
                        .resolve_against(&base, /*user_home_dir*/ None)?
                } else {
                    resolver
                        .resolve_thread_file(
                            press.source,
                            &AppServerPath::from_app_server(press.link.path),
                        )
                        .await?
                };
                color_eyre::eyre::ensure!(!path.to_url().has_host(), "expected a local file path");
                let path = path.inferred_native_path_string();
                color_eyre::eyre::ensure!(
                    std::path::Path::new(&path).is_absolute(),
                    "expected an absolute file path"
                );
                let output = tokio::task::spawn_blocking(move || {
                    std::process::Command::new("ropen")
                        .arg("--")
                        .arg(path)
                        .stdin(std::process::Stdio::null())
                        .output()
                })
                .await??;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let detail = stderr.lines().rev().find(|line| !line.trim().is_empty());
                    return Err(eyre!("{}", detail.unwrap_or("command failed")));
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                tx.send(AppEvent::RopenFailed(format!("Could not run ropen: {error}")));
            }
        });
    }
}

// Keep large file transfers off the UI thread. The destination is the original
// composer only; never redirect a late attachment into another conversation.
impl App {
    pub(crate) fn is_drop_candidate(text: &str) -> bool {
        // rdrop validates the entire batch. Avoid spawning it for slash commands.
        let path = text.strip_prefix(['\'', '"']).unwrap_or(text);
        (path.starts_with("file:///")
            || path.strip_prefix('/').is_some_and(|rest| {
                rest.split_once('/')
                    .is_some_and(|(root, _)| !root.is_empty() && !root.contains(' '))
            }))
            && text.len() <= 65536
            && !text.chars().any(char::is_control)
            && std::env::var_os("SSH_CONNECTION").is_some()
    }

    pub(super) fn paste_or_drop(&mut self, tui: &mut tui::Tui, text: String) {
        if !Self::is_drop_candidate(&text)
            || self.chat_widget.clipboard_paste_target(None).is_none()
        {
            self.chat_widget.handle_paste(text);
            return;
        }
        let Some(home) = std::env::var_os("HOME") else {
            self.chat_widget.handle_paste(text);
            return;
        };
        let helper = std::path::PathBuf::from(home).join(".local/bin/rdrop");
        let thread = self.current_displayed_thread_id();
        let tx = self.app_event_tx.clone();
        let label = std::sync::Arc::new(std::sync::OnceLock::new());
        let path = crate::clipboard_paste::normalize_pasted_path(&text);
        let name = path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .filter(|n| !n.chars().any(char::is_control))
            .unwrap_or("files");
        let _ = label.set(format!("Receiving {name}"));
        self.chat_widget.track_transfer(&label);
        tui.rdrop_pending += 1;
        tokio::spawn(async move {
            let result = tokio::process::Command::new(helper)
                .env("RDROP_CODEX_PID", std::process::id().to_string())
                .args(["--codex", &text])
                .output()
                .await;
            drop(label);
            tx.send(AppEvent::Rdrop(thread, text, result));
        });
    }

    pub(super) fn finish_drop(
        &mut self,
        thread: Option<ThreadId>,
        text: String,
        result: std::io::Result<std::process::Output>,
    ) {
        if thread != self.current_displayed_thread_id()
            || self.chat_widget.clipboard_paste_target(None).is_none()
            || self.overlay_owns_input()
            || self.reconnect.offline
        {
            self.chat_widget
                .add_warning_message("File drop target changed. Drop again to attach.".into());
            return;
        }
        match result {
            Ok(out) if out.status.success() => {
                for path in String::from_utf8_lossy(&out.stdout).lines() {
                    self.chat_widget.handle_drop(path);
                }
            }
            Ok(out) if out.status.code() == Some(2) => self.chat_widget.handle_paste(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.chat_widget.handle_paste(text)
            }
            _ => {
                // A pasted Unix path may have been ordinary text all along.
                self.chat_widget.handle_paste(text);
                self.chat_widget.add_error_message(
                    "Could not receive files over SSH. Check the client path and ropen connection."
                        .into(),
                );
            }
        }
    }
}
