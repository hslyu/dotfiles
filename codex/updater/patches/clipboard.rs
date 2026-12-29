//! SSH clipboard and file drop handling.
use super::{Patch, Result};

pub(super) fn ssh_clipboard(p: &mut Patch) -> Result<()> {
    // Reuse the cancellable image worker and its bounded raw PNG reader. Never
    // open the server desktop on SSH, even if DISPLAY happens to be set.
    let job = "clipboard_paste/image_job.rs";
    edits! { p;
        change "terminal_capabilities.rs", "pub(crate) fn needs_image_paste_worker() -> bool {\n    is_wsl_session()" =>
            r#"pub(crate) fn needs_image_paste_worker() -> bool {
    (cfg!(target_os = "linux") && is_ssh_session()) || is_wsl_session()"#;
    }
    // A Wayland clipboard reader may need to take focus momentarily. Keep
    // the worker's checks for a changed draft, thread, overlay or resume.
    edits! { p;
        change "chatwidget/clipboard.rs", "|| matches!(event, TuiEvent::FocusLost | TuiEvent::Resume)" =>
            r#"|| matches!(event, TuiEvent::Resume)
            || (matches!(event, TuiEvent::FocusLost)
                && !crate::terminal_capabilities::is_ssh_session())"#;
    }
    // Each transfer owns its label. The footer only observes live transfers.
    edits! { p;
        before "bottom_pane/chat_composer.rs", "    footer: Box<FooterState>," =>
            "    pub(super) receiving: Vec<std::sync::Weak<std::sync::OnceLock<String>>>,";
        before "bottom_pane/chat_composer.rs", "            footer: Box::new(FooterState {" =>
            "            receiving: Vec::new(),";
        before "bottom_pane/mod.rs", "    pub(crate) fn reserve_image_paste(" =>
            r#"    pub(crate) fn track_transfer(&mut self, label: &std::sync::Arc<std::sync::OnceLock<String>>) {
        self.composer.receiving.retain(|item| item.strong_count() > 0);
        self.composer.receiving.push(std::sync::Arc::downgrade(label));
    }
"#;
        before "chatwidget/clipboard.rs", "    pub(crate) fn cancel_image_paste(&mut self) {" =>
            r#"    pub(crate) fn track_transfer(&mut self, label: &std::sync::Arc<std::sync::OnceLock<String>>) {
        self.bottom_pane.track_transfer(label);
        self.request_redraw();
    }
"#;
        before "chatwidget/clipboard.rs", "                self.bottom_pane.reserve_image_paste(job.cancel.clone());" =>
            r#"                if crate::terminal_capabilities::is_ssh_session() {
                    self.track_transfer(&job.label);
                }"#;
        before "bottom_pane/chat_composer/passive_hints.rs", "        if self.image_paste_is_current() && !options.footer.is_some_and(|f| f.is_interactive) {" =>
            r#"        if !options.footer.is_some_and(|f| f.is_interactive)
            && let Some(label) = self.receiving.iter().rev().find_map(std::sync::Weak::upgrade)
        {
            let title = label.get().map(String::as_str).unwrap_or("Reading clipboard…");
            hints.add(Action, [title.to_owned().dim().into(), "Receiving…".dim().into()]);
            return Some(hints);
        }"#;
        before job, "    pub(crate) deadline: Instant," =>
            "    pub(crate) label: std::sync::Arc<std::sync::OnceLock<String>>,";
        before job, "            files: Vec::new()," => "            label: Default::default(),";
        before job, "        let cancel = job.cancel.clone();" => "        let label = job.label.clone();";
        after job, "    files: Vec<TempPath>," => "    pub(crate) received_file: Option<String>,";
        after job, "            files: Vec::new()," => "            received_file: None,";
        after job, "    Writing(TempPath)," => "    File(String),";
        after job, "                Ok(Progress::Writing(path)) => self.files.push(path)," =>
            "                Ok(Progress::File(path)) => self.received_file = Some(path),";
        before "chatwidget/clipboard.rs", "        match result {\n            Ok(paths) => {" =>
            r#"        if result.is_ok() && let Some(path) = pending.job.received_file.take() {
            self.cancel_image_paste();
            self.handle_drop(&path);
            return;
        }"#;
        change job, "let deadline = Instant::now() + TIMEOUT;" =>
            r#"let ssh = crate::terminal_capabilities::is_ssh_session();
        let timeout = if ssh { Duration::from_secs(120) } else { TIMEOUT };
        let deadline = Instant::now() + timeout;"#;
        change job, "frames.schedule_frame_in(TIMEOUT);" => "frames.schedule_frame_in(timeout);";
        change job, r#"let result = super::read_clipboard_images(active)
                    .and_then(|images| super::stage_images(images, own));
                #[cfg(target_os = "linux")]
                let result = result.or_else(|err| {
                    let png = super::try_wsl_clipboard_fallback(err, deadline, &cancel)?;
                    PastedImages::stage(png.as_slice(), ".png", own).map_err(PasteImageError::from)
                });"# =>
            r#"let native = || super::read_clipboard_images(active)
                    .and_then(|images| super::stage_images(images, own));
                #[cfg(not(target_os = "linux"))]
                let result = native();
                #[cfg(target_os = "linux")]
                let result = {
                    let stage = |png: Vec<u8>| PastedImages::stage(png.as_slice(), ".png", own)
                        .map_err(PasteImageError::from);
                    if ssh {
                        ssh_clipboard(deadline, &cancel, |title| {
                            let _ = label.set(title);
                            frames.schedule_frame();
                        }).and_then(|item| match item {
                            ClipboardItem::Png(png) => stage(png),
                            ClipboardItem::File(path) => sender.send(Progress::File(path))
                                .map_err(|_| PasteImageError::Cancelled),
                        })
                    } else {
                        native().or_else(|err| {
                            super::try_wsl_clipboard_fallback(err, deadline, &cancel).and_then(stage)
                        })
                    }
                };"#;
    }
    p.file(job)?.push_str(r#"
#[cfg(target_os = "linux")]
enum ClipboardItem { Png(Vec<u8>), File(String) }

#[cfg(target_os = "linux")]
fn ssh_clipboard(deadline: Instant, cancel: &CancellationToken, report: impl FnOnce(String)) -> Result<ClipboardItem, PasteImageError> {
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("missing HOME"))?;
    let mut command = tokio::process::Command::new(std::path::PathBuf::from(&home).join(".local/bin/rscp"));
    command.arg("--clipboard");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let png = runtime.block_on(super::wsl_image::read_command(
        command, deadline, cancel, super::MAX_PASTED_IMAGE_BYTES,
    ))?.ok_or_else(|| PasteImageError::ClipboardUnavailable(
        "check the ropen connection and the client clipboard tools".into(),
    ))?;
    if let Some(list) = png.strip_prefix(b"rdrop-uri:") {
        let invalid = || PasteImageError::ImageReadFailed("copy exactly one local file".into());
        let list = std::str::from_utf8(list).map_err(|_| invalid())?;
        let mut entries = list.lines().filter(|s| !s.is_empty() && !s.starts_with('#'));
        let uri = entries.next().ok_or_else(invalid)?;
        if entries.next().is_some() || !uri.starts_with("file:///") || uri.len() > 65536 {
            return Err(invalid());
        }
        let source = super::normalize_pasted_path(uri).ok_or_else(invalid)?;
        let name = source.file_name().and_then(|n| n.to_str()).ok_or_else(invalid)?;
        if name.chars().any(char::is_control) { return Err(invalid()); }
        report(format!("Receiving {name}"));
        let mut receive = tokio::process::Command::new(std::path::PathBuf::from(home).join(".local/bin/rdrop"));
        receive.env("RDROP_CODEX_PID", std::process::id().to_string()).args(["--clipboard-file", uri]);
        let output = runtime.block_on(super::wsl_image::read_command(receive, deadline, cancel, 65536))?
            .ok_or_else(|| PasteImageError::IoError("could not receive the copied file over SSH".into()))?;
        let path = String::from_utf8(output).map_err(|_| invalid())?;
        let path = path.strip_suffix('\n').ok_or_else(invalid)?;
        if !path.starts_with('/') || path.chars().any(char::is_control) {
            return Err(invalid());
        }
        return Ok(ClipboardItem::File(path.to_owned()));
    }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png);
    reader.into_dimensions().map_err(|_| PasteImageError::NoImage(
        "copy a screenshot or one file on the SSH client first".into(),
    ))?;
    report("Receiving screenshot.png".into());
    Ok(ClipboardItem::Png(png))
}
"#);
    Ok(())
}

pub(super) fn drop_cache(p: &mut Patch) -> Result<()> {
    // Submitted images outlive their TempPath guards. Keep only SSH drops in
    // the receiver's session cache so cleanup never needs to scan /tmp.
    let clipboard = "clipboard_paste.rs";
    edits! { p;
        change clipboard, "        Ok(self.register(Self::stage(source, &suffix, Ok)?, source_path))" =>
            r#"        let drop_dir = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".cache/rdrop")
                .join(format!("session-{}", std::process::id())))
            .filter(|dir| source_path.parent() == Some(dir.as_path()));
        let copy = Self::stage_in(source, &suffix, Ok, drop_dir.unwrap_or_else(std::env::temp_dir))?;
        Ok(self.register(copy, source_path))"#;
        before clipboard, "        let (mut tmp, path) = Builder::new()" =>
            r#"        Self::stage_in(source, suffix, own, std::env::temp_dir())
    }

    fn stage_in<T>(
        source: impl std::io::Read,
        suffix: &str,
        own: impl FnOnce(tempfile::TempPath) -> std::io::Result<T>,
        directory: PathBuf,
    ) -> std::io::Result<T> {"#;
        change clipboard, "            .suffix(suffix)\n            .tempfile()?" =>
            "            .suffix(suffix)\n            .tempfile_in(directory)?";
    }
    Ok(())
}
