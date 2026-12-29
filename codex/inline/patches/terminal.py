"""Terminal initialization, capability probes and frame output."""

PROBE = 'terminal_capabilities/terminal_probe.rs'


def patch_frames(patch):
    # Both terminal constructors and both draw methods use the same writer.
    # Pet previews and writes outside a frame still flush immediately.
    tui = 'tui.rs'
    patch.change(tui, 'CrosstermBackend<Stdout>', 'CrosstermBackend<crate::frame_output::FrameWriter<Stdout>>', count=2)
    patch.change(tui, 'CrosstermBackend::new(stdout())',
        'CrosstermBackend::new(crate::frame_output::FrameWriter::new(stdout()))',
        count=2)
    patch.change(tui,
        '        stdout().sync_update(|_| {\n            #[cfg(unix)]\n            if let Some(prepared)',
        '''        let mut frame_writer = self.terminal.backend().writer().clone();
        let output_frame = frame_writer.begin_frame();
        frame_writer.sync_update(|_| {
            #[cfg(unix)]
            if let Some(prepared)''',
        count=2)
    patch.change(tui, '        })??;\n        Ok(())',
        '        })??;\n        output_frame.finish()?;\n        Ok(())',
        count=2)
    patch.after(tui, '        let frame_requester = FrameRequester::new(draw_tx.clone());',
        '''        let inline_requester = frame_requester.clone();
        crate::inline_media::set_wake(move || inline_requester.schedule_frame());''')
    for focused in ('true', 'false'):
        patch.after('tui/event_stream.rs',
            f'                self.terminal_focused.store({focused}, Ordering::Relaxed);',
            f'                crate::inline_media::set_focused({focused});')


def patch_probe(patch):
    patch.before(PROBE, '        tty.write_all(&query)?;',
        '''        let inline_query = crate::inline_media::probe_query();
        let query_inline = !inline_query.is_empty();
        query.extend_from_slice(&inline_query);''')
    # Filter only our graphics replies out of the upstream startup input.
    patch.before(PROBE, '            query_identity,\n', '            query_inline,')
    patch.change(PROBE, '= parse_startup_input(&buffer,',
        '= parse_startup_input(&crate::inline_media::filter_probe(&buffer),')
    patch.before(PROBE, '        query_identity: bool,\n', '        query_inline: bool,')
    patch.change(PROBE, '            if startup_probe_complete(&probe, keyboard_probe)',
        '''            let inline_complete = !query_inline || crate::inline_media::observe_probe(buffer);
            if startup_probe_complete(&probe, keyboard_probe) && inline_complete''')


def patch_motion(patch):
    # Don't start a desktop session just to read motion preferences over SSH.
    motion = 'system_motion.rs'
    patch.after(motion, '        let connection = zbus::Connection::session().await.ok()?;',
        '''        if std::env::var_os("SSH_CONNECTION").is_some()
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            let bus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
            let portal = zbus::names::BusName::try_from("org.freedesktop.portal.Desktop").ok()?;
            if !bus.name_has_owner(portal).await.ok()? {
                return None;
            }
        }''')


def patch_graphics_reattach(patch):
    # Query once per newly attached WezTerm. Never let a background observer
    # read stdin or send a graphics response to another pane's editor.
    patch.after('app.rs',
        '''    fn prepare_frame_images(&mut self, tui: &tui::Tui) -> Option<crate::pets::ImageProtocol> {''',
        '''        #[cfg(unix)]
        if crate::inline_media::take_recheck() {
            tui.event_broker.recheck_graphics();
        }''')
    patch.before('tui/event_stream.rs', '    pub(crate) const SUSPEND_TIMEOUT_MESSAGE: &\'static str =',
        '''    pub(crate) fn recheck_graphics(&self) {
        // Keep any pending key/drag lookahead. Only suspend the tty reader.
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(state.source, EventBrokerState::Paused) {
            return;
        }
        state.source = EventBrokerState::Start;
        if let Some(palette) = state.palette.as_mut() {
            palette.pause();
        }
        // Dropping a stream only signals cancellation. Acquire the shared
        // reader before sending anything so a departing worker cannot read
        // the reply as keystrokes. Retry on the next tick during a paste.
        let reader = crossterm::event::TerminalEventStream::default();
        if reader.can_query() {
            let query = crate::inline_media::probe_query();
            if !query.is_empty()
                && let Err(err) = crate::terminal_probe::recheck_graphics(&query)
            {
                tracing::debug!(%err, "terminal graphics recheck failed");
            }
        }
        drop(reader);
        drop(state);
        let _ = self.resume_events_tx.send(());
    }
''')
    patch.before(PROBE, '    fn read_startup_probe(',
        '''    // As at startup, time-bound the reply and return unrelated input
    // (including pasted text) to the normal decoder, even on timeout.
    pub(crate) fn recheck_graphics(query: &[u8]) -> io::Result<()> {
        let mut tty = Tty::open()?;
        tty.write_all(query)?;
        let deadline = Instant::now() + super::DEFAULT_TIMEOUT;
        let mut buffer = Vec::new();
        let result = (|| -> io::Result<()> {
            while buffer.len() < MAX_STARTUP_PROBE_BYTES && Instant::now() < deadline {
                if !tty.poll_readable(deadline.saturating_duration_since(Instant::now()))? {
                    break;
                }
                tty.read_available(&mut buffer, deadline, MAX_STARTUP_PROBE_BYTES)?;
                if crate::inline_media::observe_probe(&buffer) {
                    break;
                }
            }
            Ok(())
        })();
        drop(tty);
        crossterm::event::buffer_input(&crate::inline_media::filter_probe(&buffer))?;
        result
    }
''')


def patch_terminal(patch):
    terminal = 'custom_terminal.rs'
    patch.after(terminal, '    pub(crate) image_placements: Vec<crate::transcript_image::ImagePlacement>,',
        '    pub(crate) inline_viewports: Vec<crate::inline_media::Placement>,')
    patch.after(terminal, '            image_placements: Vec::new(),',
        '            inline_viewports: Vec::new(),')
    patch.after(terminal, '        let mut images = std::mem::take(&mut frame.image_placements);',
        '        let inline_viewports = std::mem::take(&mut frame.inline_viewports);')
    patch.after(terminal, '    current: usize,',
        '''    inline_media: Vec<crate::inline_media::Placement>,
    inline_geometry: Option<crate::inline_media::Geometry>,''')
    patch.after(terminal, '            current: 0,',
        '            inline_media: Vec::new(),\n            inline_geometry: None,')
    patch.before(terminal, '        // Attempt to restore the cursor state',
        '        crate::inline_media::cleanup(&mut self.backend);')
    patch.before(terminal, '        let first_id = if let Some(base) = self.virtual_image_base {',
        '''        // Commit focus restoration only after the observer has fresh coordinates.
        if crate::inline_media::defer_focus_frame() {
            self.current_buffer_mut().reset();
            return Ok(());
        }''')
    patch.before(terminal,
        '        // A text clear, focus highlight, or full repaint can erase an otherwise stable image.',
        '''        let mut media = crate::inline_media::prepare(self.current_buffer_mut());
        media.extend(inline_viewports);
        let geometry = (!media.is_empty() || !self.inline_media.is_empty()).then(crate::inline_media::geometry);
        let repaint = geometry != self.inline_geometry
            || media != self.inline_media
            || crate::inline_media::rows_changed(self.previous_buffer(), self.current_buffer(), &media);
        let paint = crate::inline_media::prepare_paint(&mut media, geometry, repaint);
        if repaint {
            crate::inline_media::dirty_exposed(&mut self.buffers[1 - self.current], &self.inline_media, &media);
        }
''')
    patch.before(terminal, '        self.swap_buffers();\n\n        Backend::flush(&mut self.backend)?;',
        '''        self.inline_geometry = geometry;
        self.inline_media = media;''')
    patch.before(terminal, '        let mut redraw = Vec::new();',
        '''        let updates = inline_diff::protect(
            updates, &media, self.current_buffer(), paint.redraws_kitty(),
        );''')
    patch.change(terminal, '        self.flush_updates(updates)?;',
        '''        if paint.is_empty() {
            self.flush_updates(updates)?;
        } else {
            if let Some(DrawCommand::Put { x, y, .. }) = updates.iter().rfind(|u| u.is_put()) {
                self.last_known_cursor_pos = Position { x: *x, y: *y };
            }
            paint.write_frame(&mut self.backend, |out| draw(out, updates.into_iter()))?;
        }''')
    patch.before(terminal, 'fn diff_buffers(a: &Buffer, b: &Buffer) -> Vec<DrawCommand> {',
        '''#[path = "inline_diff.rs"]
mod inline_diff;
''')
