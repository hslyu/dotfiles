//! PDF pages use the same tmux-aware painter as inline images.
//! Read bytes through the validated app-server path; Poppler never opens a remote path.
use color_eyre::eyre::{Result, WrapErr, ensure, eyre};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Stylize,
    text::Line,
    widgets::{Paragraph, Widget},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock, mpsc},
    time::{Duration, Instant},
};

type PageResult = std::result::Result<PathBuf, String>;
use crate::inline_raster::{Metadata, PdfViewSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ViewRequest {
    page: usize,
    spec: Option<PdfViewSpec>,
}

#[derive(Clone, Debug)]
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
    let cols = (f64::from(width) * scale / cw)
        .round()
        .clamp(1.0, f64::from(spec.cols)) as u16;
    let rows = (f64::from(height) * scale / ch)
        .round()
        .clamp(1.0, f64::from(spec.rows)) as u16;
    let crop_width = (f64::from(cols) * cw / scale)
        .round()
        .clamp(1.0, f64::from(width)) as u32;
    let crop_height = (f64::from(rows) * ch / scale)
        .round()
        .clamp(1.0, f64::from(height)) as u32;
    let left = (width - crop_width) * u32::from(spec.x) / 1000;
    let top = (height - crop_height) * u32::from(spec.y) / 1000;
    let area = Rect::new(
        body.x + (spec.cols - cols) / 2,
        body.y + (spec.rows - rows) / 2,
        cols,
        rows,
    );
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
    views: HashMap<ViewRequest, PreparedView>,
    wanted_view: Option<ViewRequest>,
    shown_view: Option<PreparedView>,
    view_error: bool,
    last_wheel: Option<Instant>,
    last_click: Option<Instant>,
}

pub(crate) fn supports_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("pdf"))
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
        let mut command = Command::new("pdftoppm");
        command
            .args([
                "-f",
                &page.to_string(),
                "-l",
                &page.to_string(),
                "-singlefile",
                "-scale-to",
                "2200",
                "-jpeg",
                "-jpegopt",
                "quality=90",
            ])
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
    'requests: loop {
        let mut page = match next.take().or_else(|| requests.recv().ok()) {
            Some(page) => page,
            None => break,
        };
        while let Ok(newer) = requests.try_recv() {
            page = newer;
        }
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
            while let Ok(mut request) = view_incoming.recv() {
                while let Ok(newer) = view_incoming.try_recv() {
                    request = newer;
                }
                let source = still
                    .clone()
                    .unwrap_or_else(|| page_path(background.path(), request.page));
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
            views: HashMap::new(),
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

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> bool {
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return false;
        }
        match key.code {
            KeyCode::Char('+' | '=') => {
                self.zoom = ZOOM_LEVELS
                    .iter()
                    .copied()
                    .find(|level| *level > self.zoom)
                    .unwrap_or(400);
                return true;
            }
            KeyCode::Char('-' | '_') => {
                self.zoom = ZOOM_LEVELS
                    .iter()
                    .rev()
                    .copied()
                    .find(|level| *level < self.zoom)
                    .unwrap_or(25);
                return true;
            }
            KeyCode::Char('0') => {
                self.zoom = 100;
                self.pan_x = 500;
                self.pan_y = 0;
                return true;
            }
            _ => {}
        }
        if self.zoom > 100 {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') => self.pan_x = self.pan_x.saturating_sub(100),
                KeyCode::Right | KeyCode::Char('l') => {
                    self.pan_x = self.pan_x.saturating_add(100).min(1000)
                }
                KeyCode::Up | KeyCode::Char('k') => self.pan_y = self.pan_y.saturating_sub(100),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.pan_y = self.pan_y.saturating_add(100).min(1000)
                }
                _ => return self.handle_page_key(key),
            }
            return true;
        }
        self.handle_page_key(key)
    }

    pub(crate) fn owns_arrow(&self, key: KeyEvent) -> bool {
        self.zoom > 100
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
            && key.modifiers.is_empty()
    }

    fn handle_page_key(&mut self, key: KeyEvent) -> bool {
        let page = match key.code {
            KeyCode::PageDown | KeyCode::Down | KeyCode::Char('j' | 'n' | ' ') => {
                self.page.saturating_add(1)
            }
            KeyCode::PageUp | KeyCode::Up | KeyCode::Char('k' | 'p') => self.page.saturating_sub(1),
            KeyCode::Home => 1,
            KeyCode::End => self.pages,
            _ => return false,
        };
        self.go_to(page);
        true
    }

    pub(crate) fn handle_mouse(&mut self, kind: MouseEventKind, modifiers: KeyModifiers) -> bool {
        if matches!(kind, MouseEventKind::Down(_)) {
            self.last_click = Some(Instant::now());
            return false;
        }
        if matches!(kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            let now = Instant::now();
            let zoom_wheel = modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            let panning = self.zoom > 100 || modifiers.contains(KeyModifiers::SHIFT);
            let interval = if zoom_wheel || panning { 40 } else { 160 };
            if self
                .last_click
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(160))
                || self
                    .last_wheel
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(interval))
            {
                return true;
            }
            self.last_wheel = Some(now);
            if zoom_wheel {
                return self.handle_key(KeyEvent::new(
                    KeyCode::Char(if kind == MouseEventKind::ScrollUp {
                        '+'
                    } else {
                        '-'
                    }),
                    KeyModifiers::NONE,
                ));
            }
            if modifiers.contains(KeyModifiers::SHIFT) {
                if kind == MouseEventKind::ScrollDown {
                    self.pan_x = (self.pan_x + 50).min(1000);
                } else {
                    self.pan_x = self.pan_x.saturating_sub(50);
                }
                return true;
            }
            if self.zoom > 100 {
                if kind == MouseEventKind::ScrollDown {
                    self.pan_y = (self.pan_y + 50).min(1000);
                } else {
                    self.pan_y = self.pan_y.saturating_sub(50);
                }
                return true;
            }
        }
        if matches!(
            kind,
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
        ) {
            if kind == MouseEventKind::ScrollRight {
                self.pan_x = (self.pan_x + 50).min(1000);
            } else {
                self.pan_x = self.pan_x.saturating_sub(50);
            }
            return true;
        }
        let page = match kind {
            MouseEventKind::ScrollDown => self.page.saturating_add(1),
            MouseEventKind::ScrollUp => self.page.saturating_sub(1),
            _ => return false,
        };
        self.go_to(page);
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
        if area.height < 3 || area.width == 0 {
            return;
        }
        let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
        while let Ok((request, result)) = self.view_results.try_recv() {
            if let Some(meta) = result {
                if self.views.len() >= 32 {
                    self.views.clear();
                }
                self.views.insert(request, meta);
            } else if self.wanted_view == Some(request) {
                self.view_error = true;
            }
        }
        let spec = crate::inline_media::pdf_geometry().map(|(cell, fast)| {
            (
                PdfViewSpec {
                    cols: body.width.min(240),
                    rows: body.height.min(30),
                    cell,
                    zoom: self.zoom,
                    x: self.pan_x,
                    y: self.pan_y,
                },
                fast,
            )
        });
        let request = spec.map(|(spec, fast)| ViewRequest {
            page: self.page,
            spec: (!fast).then_some(spec),
        });
        if let Some(request) = request {
            if let Some(meta) = self.views.get(&request) {
                self.shown_view = Some(meta.clone());
                self.wanted_view = None;
                self.view_error = false;
            } else if self.image.is_some() && self.wanted_view != Some(request) {
                self.view_error = self.view_requests.send(request).is_err();
                self.wanted_view = Some(request);
            }
        }
        let message = if let Some(error) = self.error.as_deref() {
            Some(error)
        } else if self.view_error {
            Some("Could not prepare image preview. Try another zoom level or reopen the file.")
        } else if request.is_none() {
            Some("Image graphics unavailable. Enable Codex inline media in a graphics-capable terminal.")
        } else {
            match (&self.shown_view, spec) {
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
        let mut hints = vec![
            crate::footer_hint::shortcut("+/- Ctrl-wheel", "zoom"),
            crate::footer_hint::shortcut("0", "reset"),
        ];
        if self.zoom > 100 {
            hints.push(crate::footer_hint::shortcut("arrows", "pan"));
        }
        if self.label == "PDF" {
            hints.push(crate::footer_hint::shortcut("PgUp/PgDn", "page"));
        }
        hints.push(crate::footer_hint::shortcut("Esc", "close"));
        crate::footer_hint::HintLine::new(hints, area.width)
            .line
            .render(Rect::new(area.x, area.bottom() - 1, area.width, 1), buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 5 0 R >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R >>",
            "<< /Length 27 >>\nstream\n1 0 0 rg 0 0 100 100 re f\n\nendstream",
            "<< /Length 27 >>\nstream\n0 0 1 rg 0 0 100 100 re f\n\nendstream",
        ];
        let mut pdf = "%PDF-1.4\n".to_owned();
        let mut offsets = vec![0];
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 7\n0000000000 65535 f \n");
        for offset in offsets.iter().skip(1) {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        ));
        pdf.into_bytes()
    }

    #[test]
    fn pdf_path_and_invalid_bytes() {
        assert!(supports_path("/space path/MANUSCRIPT.PDF"));
        assert!(!supports_path("document.pdf.txt"));
        assert!(SidebarPdf::decode(b"not a pdf").is_err());
    }

    #[test]
    fn renders_distinct_pages_and_cleans_up() -> Result<()> {
        let mut pdf = SidebarPdf::decode(&fixture())?;
        assert_eq!(pdf.pages, 2);
        let first = image::open(pdf.image.as_ref().unwrap())?.to_rgb8();
        assert!(first.get_pixel(20, 20).0[0] >= 250);
        assert!(first.get_pixel(20, 20).0[2] <= 5);
        assert!(pdf.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)));
        let second_path = loop {
            let (page, result) = pdf.results.recv_timeout(Duration::from_secs(30))?;
            if page == 2 {
                break result.map_err(|e| eyre!(e))?;
            }
        };
        let second = image::open(&second_path)?.to_rgb8();
        assert!(second.get_pixel(20, 20).0[2] >= 250);
        assert!(second.get_pixel(20, 20).0[0] <= 5);
        assert_eq!(pdf.page, 2);
        pdf.go_to(999);
        assert_eq!(pdf.page, 2);
        assert!(pdf.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)));
        assert_eq!(pdf.page, 1);
        assert!(
            pdf.image.is_some(),
            "revisiting a rendered page is synchronous"
        );
        let directory = pdf.directory.path().to_owned();
        drop(pdf);
        for _ in 0..100 {
            if !directory.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!directory.exists());
        Ok(())
    }

    #[test]
    fn prefetches_the_next_page_and_keeps_cached_navigation_instant() -> Result<()> {
        let mut pdf = SidebarPdf::decode(&fixture())?;
        loop {
            let (page, result) = pdf.results.recv_timeout(Duration::from_secs(30))?;
            result.map_err(|e| eyre!(e))?;
            if page == 2 {
                break;
            }
        }
        pdf.go_to(2);
        assert_eq!(pdf.image, Some(page_path(pdf.directory.path(), 2)));
        for page in [1, 2, 1, 2] {
            pdf.go_to(page);
        }
        assert_eq!(pdf.page, 2);
        assert!(pdf.image.is_some());
        Ok(())
    }

    fn png_fixture() -> Result<Vec<u8>> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let image = image::RgbImage::from_fn(200, 400, |x, y| {
            if y < 200 {
                image::Rgb([255, 0, 0])
            } else if x < 100 {
                image::Rgb([0, 255, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        image.write_to(&mut bytes, image::ImageFormat::Png)?;
        Ok(bytes.into_inner())
    }

    #[test]
    fn zoom_pan_and_reset_work_for_png_and_are_bounded() -> Result<()> {
        let mut preview = SidebarPdf::decode_image(&png_fixture()?)?;
        assert_eq!(preview.label, "PNG");
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for _ in 0..20 {
            preview.handle_key(key(KeyCode::Char('+')));
        }
        assert_eq!(preview.zoom, 400);
        assert!(preview.owns_arrow(key(KeyCode::Right)));
        for _ in 0..20 {
            preview.handle_key(key(KeyCode::Right));
            preview.handle_key(key(KeyCode::Down));
        }
        assert_eq!(
            (preview.pan_x, preview.pan_y, preview.page),
            (1000, 1000, 1)
        );
        preview.handle_key(key(KeyCode::Char('0')));
        assert_eq!((preview.zoom, preview.pan_x, preview.pan_y), (100, 500, 0));
        assert!(!preview.owns_arrow(key(KeyCode::Right)));
        for _ in 0..20 {
            preview.handle_key(key(KeyCode::Char('-')));
        }
        assert_eq!(preview.zoom, 25);
        Ok(())
    }

    #[test]
    fn png_viewport_zoom_crops_pixels_and_reset_restores_fit() -> Result<()> {
        let preview = SidebarPdf::decode_image(&png_fixture()?)?;
        let spec = PdfViewSpec {
            cols: 20,
            rows: 20,
            cell: [10, 10],
            zoom: 100,
            x: 500,
            y: 0,
        };
        let view = |spec| -> Result<(Metadata, image::RgbImage)> {
            let request = ViewRequest {
                page: 1,
                spec: Some(spec),
            };
            preview.view_requests.send(request)?;
            let (returned, meta) = preview.view_results.recv_timeout(Duration::from_secs(10))?;
            assert_eq!(returned, request);
            let Some(PreparedView::Raster(meta)) = meta else {
                return Err(eyre!("viewport render failed"));
            };
            let pixels = image::open(
                crate::inline_raster::cache_directory()
                    .join(&meta.key)
                    .join("image.jpg"),
            )?
            .to_rgb8();
            Ok((meta, pixels))
        };
        let (fit, pixels) = view(spec)?;
        assert!(
            pixels
                .get_pixel(5, 5)
                .0
                .iter()
                .all(|channel| *channel > 245),
            "fit leaves white side margins"
        );
        assert!(pixels.get_pixel(100, 30).0[0] > 240, "top half is red");
        let (top, pixels) = view(PdfViewSpec { zoom: 200, ..spec })?;
        assert_ne!(fit.key, top.key);
        assert!(pixels.get_pixel(5, 5).0[0] > 240 && pixels.get_pixel(5, 5).0[1] < 10);
        let (_, pixels) = view(PdfViewSpec {
            zoom: 200,
            y: 1000,
            ..spec
        })?;
        assert!(
            pixels.get_pixel(20, 80).0[1] > 240,
            "pan reaches green lower left"
        );
        assert!(
            pixels.get_pixel(180, 80).0[2] > 240,
            "pan reaches blue lower right"
        );
        assert_eq!(
            view(spec)?.0.key,
            fit.key,
            "reset reuses the fitted viewport cache"
        );
        assert!(SidebarPdf::decode_image(b"invalid image").is_err());
        Ok(())
    }

    #[test]
    fn focus_click_and_wheel_bursts_do_not_race_through_pages() -> Result<()> {
        let mut pdf = SidebarPdf::decode(&fixture())?;
        pdf.handle_mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            KeyModifiers::NONE,
        );
        for _ in 0..100 {
            pdf.handle_mouse(MouseEventKind::ScrollDown, KeyModifiers::NONE);
        }
        assert_eq!(pdf.page, 1);
        pdf.last_wheel = Some(Instant::now() - Duration::from_millis(200));
        pdf.last_click = None;
        pdf.handle_mouse(MouseEventKind::ScrollDown, KeyModifiers::NONE);
        for _ in 0..100 {
            pdf.handle_mouse(MouseEventKind::ScrollUp, KeyModifiers::NONE);
        }
        assert_eq!(pdf.page, 2);
        Ok(())
    }

    #[test]
    fn modifier_wheel_zooms_and_pans_without_changing_pages() -> Result<()> {
        let mut preview = SidebarPdf::decode_image(&png_fixture()?)?;
        assert!(preview.handle_mouse(MouseEventKind::ScrollUp, KeyModifiers::CONTROL));
        assert_eq!(preview.zoom, 125);
        preview.handle_mouse(MouseEventKind::ScrollUp, KeyModifiers::CONTROL);
        assert_eq!(preview.zoom, 125, "coalesce a wheel burst");
        preview.last_wheel = None;
        preview.handle_mouse(MouseEventKind::ScrollDown, KeyModifiers::NONE);
        assert_eq!(preview.pan_y, 50);
        preview.last_wheel = None;
        preview.handle_mouse(MouseEventKind::ScrollDown, KeyModifiers::SHIFT);
        assert_eq!(preview.pan_x, 550);
        preview.last_wheel = None;
        preview.handle_mouse(MouseEventKind::ScrollDown, KeyModifiers::CONTROL);
        assert_eq!(preview.zoom, 100);
        assert_eq!(preview.page, 1);
        Ok(())
    }
}
