//! Sidebar documents, PDF navigation and local file actions.
use super::{Patch, Result};

pub(super) fn documents(p: &mut Patch) -> Result<()> {
    // Keep the upstream event bindings, guards and offline filter intact.
    let dispatch = "app/event_dispatch.rs";
    edits! { p;
        before dispatch, "                    | AppEvent::OpenSidebarDocument { .. }" =>
            "                    | AppEvent::Rdrop(..)";
        before dispatch, "            AppEvent::OpenSidebarDocument {" =>
            r#"            AppEvent::RopenFailed(message) => self.chat_widget.add_error_message(message),
            AppEvent::Rdrop(thread, text, result) => {
                tui.rdrop_pending = tui.rdrop_pending.saturating_sub(1);
                self.finish_drop(thread, text, result);
            }"#;
        after "bottom_pane/shortcut_hud.rs", "        let area = self.render_overlay(viewport, frame.buffer);" =>
            "        crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);";
        after "app/owned_transcript.rs", "                let buttons = close.paint(area, frame.buffer);" =>
            "                crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);";
        after "app/owned_transcript.rs", "        dialog.render(area, frame.buffer);" =>
            "        crate::inline_media::clip_viewports(&mut frame.inline_viewports, dialog.area(area));";
        after "app/sidebar_document.rs", "mod open_error;" => r#"include!("ropen.rs");"#;
        after "app.rs", "mod sidebar_document;" => "pub(crate) use sidebar_document::RopenPress;";
        after "tui/link_pointer.rs", "    pub(crate) shape: PointerShape," =>
            "    pub(crate) ropen_press: Option<crate::app::RopenPress>,";
        before "app.rs", "        if !composer_paste && Box::pin(self.handle_sidebar_input" =>
            r#"        if self.handle_ropen_mouse(tui, app_server, &event) {
            return Ok(AppRunControl::Continue);
        }"#;
        before "app_event.rs", "    OpenSidebarDocument {" =>
            r#"    RopenFailed(String),
    Rdrop(Option<ThreadId>, String, std::io::Result<std::process::Output>),"#;
        before "tui.rs", "    pub(crate) link_hover: link_pointer::LinkHover," =>
            r#"    pub(crate) rdrop_pending: usize,
    pub(crate) startup_drops: Vec<String>,"#;
        before "tui.rs", "            link_hover: link_pointer::LinkHover::default()," =>
            "            rdrop_pending: 0,\n            startup_drops: Vec::new(),";
    }
    // Startup editing is deliberately local. Wait for the live composer before
    // fetching files, and require a fresh submit after attachments are visible.
    edits! { p;
        change "startup_draft_input.rs", "                    self.bottom_pane.handle_paste(text);" =>
            r#"                    if crate::app::App::is_drop_candidate(&text) {
                        tui.startup_drops.push(text);
                    } else {
                        self.bottom_pane.handle_paste(text);
                    }"#;
        change "app/startup.rs", "startup_draft.take_submission_intent() && !startup_session_cancelled;" =>
            "startup_draft.take_submission_intent() && !startup_session_cancelled && tui.startup_drops.is_empty();";
        before "app/startup.rs", "                        if terminal_color_probe_pending" =>
            r#"                        if pending_startup_draft.is_none() && !app.pending_startup_thread_start
                            && !tui.startup_drops.is_empty() && !app.reconnect.offline
                            && !app.chat_widget.has_pending_protected_request()
                            && !app.chat_widget.has_active_view()
                        {
                            for text in std::mem::take(&mut tui.startup_drops) {
                                app.paste_or_drop(tui, text);
                            }
                        }"#;
        change "app.rs", "                    self.chat_widget.handle_paste(pasted);" =>
            "                    self.paste_or_drop(tui, pasted);";
        before "app.rs", "        if self.guard_pending_paste_submission(tui, &event) {" =>
            r#"        if tui.rdrop_pending > 0 && let TuiEvent::Key(key) = &event
            && (self.keymap.composer.submit.is_pressed(*key) || self.keymap.composer.queue.is_pressed(*key))
        {
            tui.frame_requester().schedule_frame();
            return Ok(AppRunControl::Continue);
        }"#;
        before "chatwidget/interaction.rs", "    pub(crate) fn handle_paste(&mut self, text: String) {" =>
            r#"    pub(crate) fn handle_drop(&mut self, path: &str) {
        let Ok(quoted) = shlex::try_quote(path) else { return };
        let before = self.bottom_pane.composer_local_images().len();
        self.handle_paste(format!("{quoted} "));
        // Accepted images now have their own session copy. Keep document references.
        if self.bottom_pane.composer_local_images().len() > before {
            let _ = std::fs::remove_file(path);
        }
    }
"#;
        after "lib.rs", "mod sidebar_image;" => "mod sidebar_pdf;";
        after "sidebar_image.rs", "    Text(String)," => "    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),";
    }
    let name = "app/sidebar_document.rs";
    edits! { p;
        after name, "    Image(Box<SidebarImage>)," => "    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),";
        after name, "            Ok(DocumentContent::Image(image)) => State::Image(image)," =>
            "            Ok(DocumentContent::Pdf(pdf)) => State::Pdf(pdf),";
        before name, "            State::Loading(started) => {" =>
            "            State::Pdf(pdf) => pdf.paint(body, buf, &mut frame.inline_viewports, frames),";
        after name, "    pub(super) fn owns_interaction_key(&self, key: KeyEvent) -> bool {" =>
            "        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return true; }";
    }
    live_documents(p, name)?;
    Ok(())
}

pub(super) fn live_documents(p: &mut Patch, name: &str) -> Result<()> {
    // The same decoder serves watched files and model snapshots.
    p.replace(name, "State::Image(_)", "State::Image(_) | State::Pdf(_)", 4)?;
    edits! { p;
        after name, "    pub(super) fn allows_tab_shortcut(&self, key: KeyEvent, keymap: &RuntimeKeymap) -> bool {" =>
            "        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return false; }";
        before name, "    if !(FileLink {" =>
            r#"    if crate::sidebar_pdf::supports_path(&path.inferred_native_path_string()) {
        return tokio::task::spawn_blocking(move || {
            crate::sidebar_pdf::SidebarPdf::decode(&bytes)
                .map(|pdf| DocumentContent::Pdf(Box::new(pdf)))
        }).await?;
    }"#;
        before name, "    tokio::task::spawn_blocking(move || match SidebarImage::decode(&bytes) {" =>
            r#"    if crate::inline_media::pdf_geometry().is_some() {
        return tokio::task::spawn_blocking(move || match crate::sidebar_pdf::SidebarPdf::decode_image(&bytes) {
            Ok(image) => Ok(DocumentContent::Pdf(Box::new(image))),
            Err(error) => AppServerSession::preview_text(bytes)
                .map(DocumentContent::Text)
                .map_err(|_| error),
        }).await?;
    }"#;
        before name, "                if crate::key_hint::plain(KeyCode::Enter).is_press(*key)" =>
            r#"                if let State::Pdf(pdf) = &mut doc.state && pdf.handle_key(*key) {
                    tui.frame_requester().schedule_frame();
                    return true;
                }"#;
        before name, "                } else if let State::Ready { view, cells, .. } = &mut doc.state {" =>
            r#"                } else if let State::Pdf(pdf) = &mut doc.state {
                    if pdf.handle_mouse(mouse.kind, mouse.modifiers) {
                        tui.frame_requester().schedule_frame();
                    }
                    None"#;
    }
    Ok(())
}
