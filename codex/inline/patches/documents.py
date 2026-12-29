"""Sidebar documents, PDF navigation and local file actions."""


def patch_documents(patch):
    # Keep the upstream event bindings, guards and offline filter intact.
    dispatch = 'app/event_dispatch.rs'
    patch.before(dispatch, '                    | AppEvent::OpenSidebarDocument { .. }',
        '                    | AppEvent::Rdrop(..)')
    patch.before(dispatch, '            AppEvent::OpenSidebarDocument {',
        '''            AppEvent::RopenFailed(message) => self.chat_widget.add_error_message(message),
            AppEvent::Rdrop(thread, text, result) => {
                tui.rdrop_pending = tui.rdrop_pending.saturating_sub(1);
                self.finish_drop(thread, text, result);
            }''')
    patch.after('bottom_pane/shortcut_hud.rs',
        '        let area = self.render_overlay(viewport, frame.buffer);',
        '        crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);')
    patch.after('app/owned_transcript.rs', '                let buttons = close.paint(area, frame.buffer);',
        '                crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);')
    patch.after('app/owned_transcript.rs', '        dialog.render(area, frame.buffer);',
        '        crate::inline_media::clip_viewports(&mut frame.inline_viewports, dialog.area(area));')
    patch.after('app/sidebar_document.rs', 'mod open_error;', 'include!("ropen.rs");')
    patch.after('app.rs', 'mod sidebar_document;', 'pub(crate) use sidebar_document::RopenPress;')
    patch.after('tui/link_pointer.rs', '    pub(crate) shape: PointerShape,',
        '    pub(crate) ropen_press: Option<crate::app::RopenPress>,')
    patch.before('app.rs', '        if !composer_paste && Box::pin(self.handle_sidebar_input',
        '''        if self.handle_ropen_mouse(tui, app_server, &event) {
            return Ok(AppRunControl::Continue);
        }''')
    patch.before('app_event.rs', '    OpenSidebarDocument {',
        '''    RopenFailed(String),
    Rdrop(Option<ThreadId>, String, std::io::Result<std::process::Output>),''')
    patch.before('tui.rs', '    pub(crate) link_hover: link_pointer::LinkHover,',
        '    pub(crate) rdrop_pending: usize,\n    pub(crate) startup_drops: Vec<String>,')
    patch.before('tui.rs', '            link_hover: link_pointer::LinkHover::default(),',
        '            rdrop_pending: 0,\n            startup_drops: Vec::new(),')
    # Startup editing is deliberately local. Wait for the live composer before
    # fetching files, and require a fresh submit after attachments are visible.
    patch.change('startup_draft_input.rs', '                    self.bottom_pane.handle_paste(text);',
        """                    if crate::app::App::is_drop_candidate(&text) {
                        tui.startup_drops.push(text);
                    } else {
                        self.bottom_pane.handle_paste(text);
                    }""")
    patch.change('app/startup.rs', 'startup_draft.take_submission_intent() && !startup_session_cancelled;',
        'startup_draft.take_submission_intent() && !startup_session_cancelled && tui.startup_drops.is_empty();')
    patch.before('app/startup.rs', '                        if terminal_color_probe_pending',
        '''                        if pending_startup_draft.is_none() && !app.pending_startup_thread_start
                            && !tui.startup_drops.is_empty() && !app.reconnect.offline
                            && !app.chat_widget.has_pending_protected_request()
                            && !app.chat_widget.has_active_view()
                        {
                            for text in std::mem::take(&mut tui.startup_drops) {
                                app.paste_or_drop(tui, text);
                            }
                        }''')
    patch.change('app.rs', '                    self.chat_widget.handle_paste(pasted);',
        '                    self.paste_or_drop(tui, pasted);')
    patch.before('app.rs', '        if self.guard_pending_paste_submission(tui, &event) {',
        '''        if tui.rdrop_pending > 0 && let TuiEvent::Key(key) = &event
            && (self.keymap.composer.submit.is_pressed(*key) || self.keymap.composer.queue.is_pressed(*key))
        {
            tui.frame_requester().schedule_frame();
            return Ok(AppRunControl::Continue);
        }''')
    patch.before('chatwidget/interaction.rs', '    pub(crate) fn handle_paste(&mut self, text: String) {',
        '''    pub(crate) fn handle_drop(&mut self, path: &str) {
        let Ok(quoted) = shlex::try_quote(path) else { return };
        let before = self.bottom_pane.composer_local_images().len();
        self.handle_paste(format!("{quoted} "));
        // Accepted images now have their own session copy. Keep document references.
        if self.bottom_pane.composer_local_images().len() > before {
            let _ = std::fs::remove_file(path);
        }
    }
''')
    patch.after('lib.rs', 'mod sidebar_image;', 'mod sidebar_pdf;')
    patch.after('sidebar_image.rs', '    Text(String),', '    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),')
    name = 'app/sidebar_document.rs'
    patch.after(name, '    Image(Box<SidebarImage>),', '    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),')
    patch.after(name, '            Ok(DocumentContent::Image(image)) => State::Image(image),',
        '            Ok(DocumentContent::Pdf(pdf)) => State::Pdf(pdf),')
    patch.before(name, '            State::Loading(started) => {',
        '            State::Pdf(pdf) => pdf.paint(body, buf, &mut frame.inline_viewports, frames),')
    patch.after(name, '    pub(super) fn owns_interaction_key(&self, key: KeyEvent) -> bool {',
        '        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return true; }')
    patch_live_documents(patch, name)


def patch_live_documents(patch, name):
    # The same decoder serves watched files and model snapshots.
    patch.change(name, 'State::Image(_)', 'State::Image(_) | State::Pdf(_)', count=4)
    patch.after(name,
        '    pub(super) fn allows_tab_shortcut(&self, key: KeyEvent, keymap: &RuntimeKeymap) -> bool {',
        '''        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return false; }''')
    patch.before(name, '    if !(FileLink {',
        '''    if crate::sidebar_pdf::supports_path(&path.inferred_native_path_string()) {
        return tokio::task::spawn_blocking(move || {
            crate::sidebar_pdf::SidebarPdf::decode(&bytes)
                .map(|pdf| DocumentContent::Pdf(Box::new(pdf)))
        }).await?;
    }''')
    patch.before(name, '    tokio::task::spawn_blocking(move || match SidebarImage::decode(&bytes) {',
        '''    if crate::inline_media::pdf_geometry().is_some() {
        return tokio::task::spawn_blocking(move || match crate::sidebar_pdf::SidebarPdf::decode_image(&bytes) {
            Ok(image) => Ok(DocumentContent::Pdf(Box::new(image))),
            Err(error) => AppServerSession::preview_text(bytes)
                .map(DocumentContent::Text)
                .map_err(|_| error),
        }).await?;
    }''')
    patch.before(name, '                if crate::key_hint::plain(KeyCode::Enter).is_press(*key)',
        '''                if let State::Pdf(pdf) = &mut doc.state && pdf.handle_key(*key) {
                    tui.frame_requester().schedule_frame();
                    return true;
                }''')
    patch.before(name, '                } else if let State::Ready { view, cells, .. } = &mut doc.state {',
        '''                } else if let State::Pdf(pdf) = &mut doc.state {
                    if pdf.handle_mouse(mouse.kind, mouse.modifiers) {
                        tui.frame_requester().schedule_frame();
                    }
                    None''')
