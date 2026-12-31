//! Terminal initialization, capability probes and frame output.
use super::{Patch, Result};
const PROBE: &str = "terminal_capabilities/terminal_probe.rs";

pub(super) fn frames(p: &mut Patch) -> Result<()> {
    // Both terminal constructors and both draw methods use the same writer.
    // Pet previews and writes outside a frame still flush immediately.
    let tui = "tui.rs";
    p.replace(tui, "CrosstermBackend<Stdout>", "CrosstermBackend<crate::frame_output::FrameWriter<Stdout>>", 2)?;
    p.replace(
        tui,
        "CrosstermBackend::new(stdout())",
        "CrosstermBackend::new(crate::frame_output::FrameWriter::new(stdout()))",
        2,
    )?;
    p.replace(
        tui,
        r#"        stdout().sync_update(|_| {
            #[cfg(unix)]
            if let Some(prepared)"#,
        r#"        let mut frame_writer = self.terminal.backend().writer().clone();
        let output_frame = frame_writer.begin_frame();
        frame_writer.sync_update(|_| {
            #[cfg(unix)]
            if let Some(prepared)"#,
        2,
    )?;
    p.replace(
        tui,
        "        })??;\n        Ok(())",
        "        })??;\n        output_frame.finish()?;\n        Ok(())",
        2,
    )?;
    edits! { p;
        after tui, "        let frame_requester = FrameRequester::new(draw_tx.clone());" =>
            r#"        let inline_requester = frame_requester.clone();
        crate::inline_media::set_wake(move || inline_requester.schedule_frame());"#;
    }
    for focused in ["true", "false"] {
        p.after(
            "tui/event_stream.rs",
            &format!("                self.terminal_focused.store({focused}, Ordering::Relaxed);"),
            &format!("                crate::inline_media::set_focused({focused});"),
        )?;
    }
    Ok(())
}

pub(super) fn probe(p: &mut Patch) -> Result<()> {
    edits! { p;
        before PROBE, "        tty.write_all(&query)?;" =>
            r#"        let inline_query = crate::inline_media::probe_query();
        let query_inline = !inline_query.is_empty();
        query.extend_from_slice(&inline_query);"#;
    }
    // Filter only our graphics replies out of the upstream startup input.
    edits! { p;
        before PROBE, "            query_identity,\n" => "            query_inline,";
        change PROBE, "= parse_startup_input(&buffer," =>
            "= parse_startup_input(&crate::inline_media::filter_probe(&buffer),";
        before PROBE, "        query_identity: bool,\n" => "        query_inline: bool,";
        change PROBE, "            if startup_probe_complete(&probe, keyboard_probe)" =>
            r#"            let inline_complete = !query_inline || crate::inline_media::observe_probe(buffer);
            if startup_probe_complete(&probe, keyboard_probe) && inline_complete"#;
    }
    Ok(())
}

pub(super) fn motion(p: &mut Patch) -> Result<()> {
    // Don't start a desktop session just to read motion preferences over SSH.
    let motion = "system_motion.rs";
    edits! { p;
        after motion, "        let connection = zbus::Connection::session().await.ok()?;" =>
            r#"        if std::env::var_os("SSH_CONNECTION").is_some()
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            let bus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
            let portal = zbus::names::BusName::try_from("org.freedesktop.portal.Desktop").ok()?;
            if !bus.name_has_owner(portal).await.ok()? {
                return None;
            }
        }"#;
    }
    Ok(())
}

pub(super) fn graphics_reattach(p: &mut Patch) -> Result<()> {
    // Query once per newly attached WezTerm. Never let a background observer
    // read stdin or send a graphics response to another pane's editor.
    edits! { p;
        after "app.rs", "    fn prepare_frame_images(&mut self, tui: &tui::Tui) -> Option<crate::pets::ImageProtocol> {" =>
            r#"        #[cfg(unix)]
        if crate::inline_media::take_recheck() {
            tui.event_broker.recheck_graphics();
        }"#;
        before "tui/event_stream.rs", "    pub(crate) const SUSPEND_TIMEOUT_MESSAGE: &'static str =" =>
            r#"    pub(crate) fn recheck_graphics(&self) {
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
"#;
        before PROBE, "    fn read_startup_probe(" =>
            r#"    // As at startup, time-bound the reply and return unrelated input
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
"#;
    }
    Ok(())
}

pub(super) fn terminal(p: &mut Patch) -> Result<()> {
    let terminal = "custom_terminal.rs";
    edits! { p;
        after terminal, "    pub(crate) image_placements: Vec<crate::transcript_image::ImagePlacement>," =>
            "    pub(crate) inline_viewports: Vec<crate::inline_media::Placement>,";
        after terminal, "            image_placements: Vec::new()," => "            inline_viewports: Vec::new(),";
        after terminal, "        let mut images = std::mem::take(&mut frame.image_placements);" =>
            "        let inline_viewports = std::mem::take(&mut frame.inline_viewports);";
        after terminal, "    current: usize," =>
            r#"    inline_media: Vec<crate::inline_media::Placement>,
    inline_geometry: Option<crate::inline_media::Geometry>,"#;
        after terminal, "            current: 0," =>
            "            inline_media: Vec::new(),\n            inline_geometry: None,";
        before terminal, "        // Attempt to restore the cursor state" =>
            "        crate::inline_media::cleanup(&mut self.backend);";
        before terminal, "        let first_id = if let Some(base) = self.virtual_image_base {" =>
            r#"        // Commit focus restoration only after the observer has fresh coordinates.
        if crate::inline_media::defer_focus_frame() {
            self.current_buffer_mut().reset();
            return Ok(());
        }"#;
        before terminal, "        // A text clear, focus highlight, or full repaint can erase an otherwise stable image." =>
            r#"        let mut media = crate::inline_media::prepare(self.current_buffer_mut());
        media.extend(inline_viewports);
        let geometry = (!media.is_empty() || !self.inline_media.is_empty()).then(crate::inline_media::geometry);
        let repaint = geometry != self.inline_geometry
            || media != self.inline_media
            || crate::inline_media::rows_changed(self.previous_buffer(), self.current_buffer(), &media);
        let paint = crate::inline_media::prepare_paint(&mut media, geometry, repaint, |p| {
            geometry == self.inline_geometry && self.inline_media.contains(p)
                && !crate::inline_media::rows_changed(
                    self.previous_buffer(), self.current_buffer(), std::slice::from_ref(p),
                )
        });
        if repaint {
            crate::inline_media::dirty_exposed(&mut self.buffers[1 - self.current], &self.inline_media, &media);
        }
"#;
        before terminal, "        self.swap_buffers();\n\n        Backend::flush(&mut self.backend)?;" =>
            r#"        self.inline_geometry = geometry;
        self.inline_media = media;"#;
        before terminal, "        let mut redraw = Vec::new();" =>
            r#"        let updates = inline_diff::protect(
            updates, &media, self.current_buffer(), paint.redraws_kitty(),
        );"#;
        change terminal, "        self.flush_updates(updates)?;" =>
            r#"        if paint.is_empty() {
            self.flush_updates(updates)?;
        } else {
            if let Some(DrawCommand::Put { x, y, .. }) = updates.iter().rfind(|u| u.is_put()) {
                self.last_known_cursor_pos = Position { x: *x, y: *y };
            }
            paint.write_frame(&mut self.backend, |out| draw(out, updates.into_iter()))?;
        }"#;
        before terminal, "fn diff_buffers(a: &Buffer, b: &Buffer) -> Vec<DrawCommand> {" =>
            r#"#[path = "inline_diff.rs"]
mod inline_diff;
"#;
    }
    Ok(())
}
