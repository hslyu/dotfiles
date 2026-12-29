//! PDF pages use the same tmux-aware painter as inline images.
//! Read bytes through the validated app-server path; Poppler never opens a remote path.
use crate::footer_hint::{Hint, HintFocus};
use crate::inline_raster::{Metadata, PdfViewSpec};
use color_eyre::eyre::{Result, WrapErr, ensure, eyre};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use lru::LruCache;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Stylize,
    text::Line,
    widgets::{Paragraph, Widget},
};
use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock, mpsc},
    time::{Duration, Instant},
};

type PageResult = std::result::Result<PathBuf, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ViewRequest {
    page: usize,
    spec: Option<PdfViewSpec>,
}

#[derive(Debug)]
enum PreparedView {
    Raster(Metadata),
    Asset(Metadata, [u32; 2]),
}

fn viewport_crop(body: Rect, spec: PdfViewSpec, [width, height]: [u32; 2]) -> (Rect, [u32; 4]) {
    let [cw, ch] = spec.cell.map(f64::from);
    let scale = (f64::from(spec.cols) * cw / f64::from(width))
        .min(f64::from(spec.rows) * ch / f64::from(height))
        * f64::from(spec.zoom)
        / 100.0;
    let axis = |pixels: u32, cell: f64, limit: u16, pan: u16| {
        let cells = (f64::from(pixels) * scale / cell).round().clamp(1., f64::from(limit)) as u16;
        let crop = (f64::from(cells) * cell / scale).round().clamp(1., f64::from(pixels)) as u32;
        let start = (u64::from(pixels - crop) * u64::from(pan) / 1000) as u32;
        (cells, start, crop)
    };
    let (cols, left, crop_width) = axis(width, cw, spec.cols, spec.x);
    let (rows, top, crop_height) = axis(height, ch, spec.rows, spec.y);
    let area =
        Rect::new(body.x + (spec.cols - cols) / 2, body.y + (spec.rows - rows) / 2, cols, rows);
    (area, [left, top, crop_width, crop_height])
}

const ZOOM_LEVELS: &[u16] = &[25, 50, 75, 100, 125, 150, 200, 250, 300, 400];

#[derive(Debug)]
pub(crate) struct SidebarPdf {
    directory: Arc<tempfile::TempDir>,
    frames: Arc<OnceLock<crate::tui::FrameRequester>>,
    pages: usize,
    page: usize,
    image: Option<PathBuf>,
    requests: mpsc::Sender<usize>,
    results: mpsc::Receiver<(usize, PageResult)>,
    error: Option<String>,
    label: String,
    zoom: u16,
    pan_x: u16,
    pan_y: u16,
    view_requests: mpsc::Sender<ViewRequest>,
    view_results: mpsc::Receiver<(ViewRequest, Option<PreparedView>)>,
    views: LruCache<ViewRequest, Arc<PreparedView>>,
    wanted_view: Option<ViewRequest>,
    shown_view: Option<Arc<PreparedView>>,
    view_error: bool,
    last_wheel: Option<Instant>,
    last_click: Option<Instant>,
}

pub(crate) fn supports_path(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("pdf"))
}

// Bound external render time and isolate stdin from the interactive terminal.
fn run(mut command: Command) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .wrap_err("PDF preview requires pdfinfo and pdftoppm (poppler-utils)")?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "Could not render PDF (invalid, encrypted, or unsupported document)"
            );
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(eyre!("PDF rendering timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn render_page(directory: &Path, page: usize) -> Result<PathBuf> {
    let image = page_path(directory, page);
    if !image.is_file() {
        let prefix = directory.join(format!("render-{page}"));
        let page = page.to_string();
        let mut command = Command::new("pdftoppm");
        command
            .args(["-f", &page, "-l", &page, "-singlefile", "-scale-to", "2200"])
            .args(["-jpeg", "-jpegopt", "quality=90"])
            .arg(directory.join("source.pdf"))
            .arg(&prefix)
            .stdout(Stdio::null());
        run(command)?;
        // Publish complete files so a cache hit never reads an in-flight JPEG.
        std::fs::rename(prefix.with_extension("jpg"), &image)
            .wrap_err("PDF renderer did not produce a page")?;
    }
    Ok(image)
}

fn page_path(directory: &Path, page: usize) -> PathBuf {
    directory.join(format!("page-{page}.jpg"))
}

// One worker per document bounds CPU use. New navigation supersedes queued
// requests, and foreground pages take priority over neighboring-page prefetch.
fn worker(
    directory: Arc<tempfile::TempDir>,
    frames: Arc<OnceLock<crate::tui::FrameRequester>>,
    pages: usize,
    requests: mpsc::Receiver<usize>,
    results: mpsc::Sender<(usize, PageResult)>,
) {
    let mut next = Some(1);
    'requests: while let Some(page) = next.take().or_else(|| requests.recv().ok()) {
        let page = requests.try_iter().last().unwrap_or(page);
        for candidate in [page, page.saturating_add(1), page.saturating_sub(1)] {
            match requests.try_recv() {
                Ok(newer) => {
                    next = Some(newer);
                    continue 'requests;
                }
                Err(mpsc::TryRecvError::Disconnected) => break 'requests,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if !(1..=pages).contains(&candidate) {
                continue;
            }
            let result =
                render_page(directory.path(), candidate).map_err(|error| format!("{error:#}"));
            if results.send((candidate, result)).is_err() {
                break 'requests;
            }
            if candidate == page
                && let Some(frames) = frames.get()
            {
                frames.schedule_frame();
            }
        }
    }
}

fn wheel_pan(position: u16, forward: bool) -> u16 {
    if forward {
        (position + 50).min(1000)
    } else {
        position.saturating_sub(50)
    }
}

impl SidebarPdf {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 32_000_000, "PDF preview limit is 32 MB");
        ensure!(bytes.starts_with(b"%PDF-"), "Not a PDF document");
        let directory = Arc::new(tempfile::tempdir()?);
        std::fs::write(directory.path().join("source.pdf"), bytes)?;
        let info_path = directory.path().join("info.txt");
        let mut command = Command::new("pdfinfo");
        command
            .env("LC_ALL", "C")
            .arg(directory.path().join("source.pdf"))
            .stdout(std::fs::File::create(&info_path)?);
        run(command)?;
        let info = std::fs::read_to_string(info_path)?;
        let pages = info
            .lines()
            .find_map(|line| line.strip_prefix("Pages:")?.trim().parse::<usize>().ok())
            .filter(|count| *count > 0)
            .ok_or_else(|| eyre!("Could not read PDF page count"))?;
        let image = render_page(directory.path(), 1)?;
        Ok(Self::start(directory, pages, image, "PDF".into(), true))
    }

    pub(crate) fn decode_image(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 32_000_000, "Image preview limit is 32 MB");
        let directory = Arc::new(tempfile::tempdir()?);
        let image = directory.path().join("source.image");
        std::fs::write(&image, bytes)?;
        let (label, _, _) = crate::inline_raster::image_info(&image)
            .ok_or_else(|| eyre!("Invalid or unsupported image (maximum 16 million pixels)"))?;
        Ok(Self::start(directory, 1, image, label, false))
    }

    fn start(
        directory: Arc<tempfile::TempDir>,
        pages: usize,
        image: PathBuf,
        label: String,
        pdf: bool,
    ) -> Self {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, results) = mpsc::channel();
        // Workers wake the TUI on completion. The first paint drains any earlier results.
        let frames = Arc::new(OnceLock::new());
        if pdf {
            let background = Arc::clone(&directory);
            let frames = Arc::clone(&frames);
            std::thread::spawn(move || worker(background, frames, pages, incoming, outgoing));
        }
        let (view_requests, view_incoming) = mpsc::channel::<ViewRequest>();
        let (view_outgoing, view_results) = mpsc::channel();
        let background = Arc::clone(&directory);
        let redraw = Arc::clone(&frames);
        let still = (!pdf).then(|| image.clone());
        std::thread::spawn(move || {
            while let Ok(request) = view_incoming.recv() {
                let request = view_incoming.try_iter().last().unwrap_or(request);
                let source =
                    still.clone().unwrap_or_else(|| page_path(background.path(), request.page));
                let result = match request.spec {
                    Some(spec) => crate::inline_raster::prepare_pdf_view(&source, spec)
                        .map(PreparedView::Raster),
                    None => crate::inline_raster::prepare_pdf_asset(&source)
                        .map(|(meta, size)| PreparedView::Asset(meta, size)),
                };
                if view_outgoing.send((request, result)).is_err() {
                    break;
                }
                if let Some(frames) = redraw.get() {
                    frames.schedule_frame();
                }
            }
        });
        Self {
            directory,
            frames,
            pages,
            page: 1,
            image: Some(image),
            requests,
            results,
            error: None,
            label,
            zoom: 100,
            pan_x: 500,
            pan_y: 0,
            view_requests,
            view_results,
            views: LruCache::new(NonZeroUsize::new(32).unwrap()),
            wanted_view: None,
            shown_view: None,
            view_error: false,
            last_wheel: None,
            last_click: None,
        }
    }

    fn go_to(&mut self, page: usize) {
        let page = page.clamp(1, self.pages);
        if self.page == page {
            return;
        }
        self.page = page;
        self.pan_x = 500;
        self.pan_y = 0;
        self.shown_view = None;
        let cached = page_path(self.directory.path(), page);
        self.image = cached.is_file().then_some(cached);
        self.error = None;
        if self.requests.send(page).is_err() && self.image.is_none() {
            self.error = Some("PDF renderer stopped. Reopen this file to retry.".into());
        }
    }

    fn zoom(&mut self, increase: bool) {
        let levels = ZOOM_LEVELS;
        let index = if increase {
            levels.partition_point(|&level| level <= self.zoom).min(levels.len() - 1)
        } else {
            levels.partition_point(|&level| level < self.zoom).saturating_sub(1)
        };
        self.zoom = levels[index];
    }

    pub(crate) fn owns_arrow(&self, key: KeyEvent) -> bool {
        self.zoom > 100
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
            && key.modifiers.is_empty()
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> bool {
        use KeyCode::*;
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return false;
        }
        let pan = self.zoom > 100;
        match key.code {
            Char('+' | '=') => self.zoom(true),
            Char('-' | '_') => self.zoom(false),
            Char('0') => {
                self.zoom = 100;
                self.pan_x = 500;
                self.pan_y = 0;
            }
            Left | Char('h') if pan => self.pan_x = self.pan_x.saturating_sub(100),
            Right | Char('l') if pan => self.pan_x = (self.pan_x + 100).min(1000),
            Up | Char('k') if pan => self.pan_y = self.pan_y.saturating_sub(100),
            Down | Char('j') if pan => self.pan_y = (self.pan_y + 100).min(1000),
            PageDown | Down | Char('j' | 'n' | ' ') => self.go_to(self.page.saturating_add(1)),
            PageUp | Up | Char('k' | 'p') => self.go_to(self.page.saturating_sub(1)),
            Home => self.go_to(1),
            End => self.go_to(self.pages),
            _ => return false,
        }
        true
    }

    pub(crate) fn handle_mouse(&mut self, kind: MouseEventKind, modifiers: KeyModifiers) -> bool {
        use MouseEventKind::*;
        let now = Instant::now();
        let forward = match kind {
            Down(_) => {
                self.last_click = Some(now);
                return false;
            }
            ScrollLeft | ScrollRight => {
                self.pan_x = wheel_pan(self.pan_x, kind == ScrollRight);
                return true;
            }
            ScrollUp | ScrollDown => kind == ScrollDown,
            _ => return false,
        };
        let zoom = modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let horizontal = modifiers.contains(KeyModifiers::SHIFT);
        let interval = if zoom || horizontal || self.zoom > 100 { 40 } else { 160 };
        let recent = |event: Option<Instant>, ms| {
            event.is_some_and(|last| now.duration_since(last) < Duration::from_millis(ms))
        };
        if recent(self.last_click, 160) || recent(self.last_wheel, interval) {
            return true;
        }
        self.last_wheel = Some(now);
        if zoom {
            self.zoom(!forward);
        } else if horizontal {
            self.pan_x = wheel_pan(self.pan_x, forward);
        } else if self.zoom > 100 {
            self.pan_y = wheel_pan(self.pan_y, forward);
        } else if forward {
            self.go_to(self.page.saturating_add(1));
        } else {
            self.go_to(self.page.saturating_sub(1));
        }
        true
    }

    pub(crate) fn paint(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        viewports: &mut Vec<crate::inline_media::Placement>,
        frames: &crate::tui::FrameRequester,
    ) {
        if area.is_empty() {
            return;
        }
        self.frames.get_or_init(|| frames.clone());
        loop {
            match self.results.try_recv() {
                Ok((page, _)) if page != self.page => continue,
                Ok((_, Ok(path))) => {
                    self.image = Some(path);
                    self.error = None;
                }
                Ok((_, Err(error))) => self.error = Some(error),
                Err(mpsc::TryRecvError::Disconnected) if self.image.is_none() => {
                    self.error = Some("PDF renderer stopped. Reopen this file to retry.".into());
                    break;
                }
                Err(_) => break,
            }
        }
        Line::from(if self.label == "PDF" {
            format!("PDF · page {} / {} · {}%", self.page, self.pages, self.zoom)
        } else {
            format!("{} · {}%", self.label, self.zoom)
        })
        .dim()
        .render(area, buf);
        if area.height < 3 {
            return;
        }
        let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
        while let Ok((request, result)) = self.view_results.try_recv() {
            if let Some(meta) = result {
                self.views.put(request, Arc::new(meta));
            } else if self.wanted_view == Some(request) {
                self.view_error = true;
            }
        }
        let view = crate::inline_media::pdf_geometry().map(|(cell, fast)| {
            let spec = PdfViewSpec {
                cols: body.width.min(240),
                rows: body.height.min(30),
                cell,
                zoom: self.zoom,
                x: self.pan_x,
                y: self.pan_y,
            };
            // Kitty can reuse one asset for all zoom and pan positions.
            let request = ViewRequest { page: self.page, spec: (!fast).then_some(spec) };
            if let Some(meta) = self.views.get(&request) {
                self.shown_view = Some(Arc::clone(meta));
                self.wanted_view = None;
                self.view_error = false;
            } else if self.image.is_some() && self.wanted_view != Some(request) {
                self.view_error = self.view_requests.send(request).is_err();
                self.wanted_view = Some(request);
            }
            (spec, fast)
        });
        let message = if let Some(error) = self.error.as_deref() {
            Some(error)
        } else if self.view_error {
            Some("Could not prepare image preview. Try another zoom level or reopen the file.")
        } else if view.is_none() {
            Some(
                "Image graphics unavailable. Enable Codex inline media in a graphics-capable terminal.",
            )
        } else {
            match (self.shown_view.as_deref(), view) {
                (Some(PreparedView::Asset(meta, size)), Some((spec, true))) => {
                    let (area, crop) = viewport_crop(body, spec, *size);
                    viewports.push(crate::inline_media::viewport(area, &meta.key, Some(crop)));
                    None
                }
                (Some(PreparedView::Raster(meta)), _) => {
                    // A previously prepared view can outlive a sidebar resize.
                    let area = Rect::new(
                        body.x,
                        body.y,
                        meta.cols.min(body.width),
                        meta.rows.min(body.height),
                    );
                    viewports.push(crate::inline_media::viewport(area, &meta.key, None));
                    None
                }
                _ => Some("Rendering page…"),
            }
        };
        if let Some(message) = message {
            Paragraph::new(message).render(body, buf);
        }
        let mut hints = vec![Hint::key("+/- Ctrl-wheel", "zoom"), Hint::key("0", "reset")];
        if self.zoom > 100 {
            hints.push(Hint::key("arrows", "pan"));
        }
        if self.label == "PDF" {
            hints.push(Hint::key("PgUp/PgDn", "page"));
        }
        hints.push(Hint::key("Esc", "close"));
        HintFocus::Active
            .render_row(hints, area.width)
            .line
            .render(Rect::new(area.x, area.bottom() - 1, area.width, 1), buf);
    }
}
