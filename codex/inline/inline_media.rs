//! Local IEEE math and image painting for the owned Codex transcript.
use crate::inline_raster::{self, CellSize, Metadata as Media, Raster};
use lru::LruCache;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use std::collections::HashMap;
use std::hash::Hash;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
#[path = "inline_kitty.rs"]
mod kitty;
pub(crate) use kitty::{filter_probe, set_wake, take_recheck};

mod paint;
mod terminal;

pub(crate) use paint::{cleanup, dirty_exposed, prepare_paint, rows_changed};
use terminal::helper;
pub(crate) use terminal::{
    Geometry, defer_focus_frame, geometry, observe_probe, pdf_geometry, probe_query, set_active,
    set_focused,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    Cells { left: u16, top: u16 },
    Pixels([u32; 4]),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PlacementKind {
    Draft(Arc<[u8]>),
    Transcript,
    Viewport,
    Fragment,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Placement {
    key: String,
    area: Rect,
    source: Source,
    kind: PlacementKind,
}

impl Placement {
    pub(crate) fn area(&self) -> Rect {
        self.area
    }

    // Run on Codex's thumbnail worker. Draft pixels never enter the on-disk cache.
    pub(crate) fn draft(image: crate::transcript_image::TranscriptImage) -> Option<Self> {
        let area = Rect::new(0, 0, image.columns, image.rows);
        let pixels = image::DynamicImage::ImageRgba8(image.pixels).into_rgb8();
        if image.protocol == crate::pets::ImageProtocol::Sixel {
            return Self::draft_sixel(
                area,
                &pixels,
                [image.cell_width as u16, image.cell_height as u16],
            );
        }
        let mut png = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png).ok()?;
        Some(Self::draft_packet(
            area,
            Source::Pixels([0, 0, pixels.width(), pixels.height()]),
            png.into_inner(),
        ))
    }

    fn draft_sixel(area: Rect, pixels: &image::RgbImage, cell: CellSize) -> Option<Self> {
        let packet = Raster::new(pixels, cell).slice(0, 0, area.width, area.height, true)?;
        Some(Self::draft_packet(area, Source::Cells { left: 0, top: 0 }, packet))
    }

    fn draft_packet(area: Rect, source: Source, packet: Vec<u8>) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            key: format!("draft-{:x}", Sha256::digest(&packet)),
            area,
            source,
            kind: PlacementKind::Draft(packet.into()),
        }
    }

    pub(crate) fn at(mut self, area: Rect) -> Self {
        self.area = area;
        self
    }

    fn can_replace(&self, next: &Self) -> bool {
        if self.kind == PlacementKind::Transcript || next.kind == PlacementKind::Transcript {
            // For a stable image ID and slot, Kitty moves or crops the existing
            // placement. At fixed coordinates a selection can swap the raster
            // before retiring the old one. Neither needs a blank frame.
            return self.kind == next.kind && (self.key == next.key || self.area == next.area);
        }
        self.area == next.area
            || (self.kind == PlacementKind::Viewport
                && next.kind == PlacementKind::Viewport
                && self.key == next.key
                && matches!((self.source, next.source), (Source::Pixels(_), Source::Pixels(_))))
    }

    fn fragment(&self, area: Rect) -> Self {
        let dx = area.x - self.area.x;
        let dy = area.y - self.area.y;
        let source = match self.source {
            Source::Cells { left, top } => Source::Cells { left: left + dx, top: top + dy },
            Source::Pixels([x, y, width, height]) => {
                let (dx, width) = pixel_span(width, dx, area.width, self.area.width);
                let (dy, height) = pixel_span(height, dy, area.height, self.area.height);
                Source::Pixels([x + dx, y + dy, width, height])
            }
        };
        Self {
            key: self.key.clone(),
            area,
            source,
            kind: PlacementKind::Fragment,
        }
    }
}

fn pixel_span(pixels: u32, offset: u16, count: u16, cells: u16) -> (u32, u32) {
    let boundary = |cell| (u64::from(pixels) * u64::from(cell) / u64::from(cells)) as u32;
    let start = boundary(offset);
    (start, (boundary(offset + count) - start).max(1))
}

// Layouts can outlive the raster cache. Keep TeX in this process only, keyed
// by the renderer identity (including delimiters), never in the terminal grid.
struct MathSource {
    latex: Box<str>,
    selected_key: Option<String>,
}
static MATH_SOURCE: OnceLock<Mutex<HashMap<String, MathSource>>> = OnceLock::new();

static MATH_MARKER: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new("\u{e000}([0-9a-f]{16}):([0-9]{2}):([0-9]{1,3})\u{e001}").unwrap()
});

// An image may extend well beyond the last character of its hidden marker.
// Select the whole marker even if both drag endpoints are in that extension.
pub(crate) fn math_hit(line: &str, column: usize) -> Option<std::ops::Range<usize>> {
    if !line.contains('\u{e000}') {
        return None;
    }
    let caps = MATH_MARKER.captures(line)?;
    let marker = caps.get(0)?;
    let left = unicode_width::UnicodeWidthStr::width(&line[..marker.start()]);
    let width = caps[3].parse::<usize>().ok()?;
    if !MATH_SOURCE.get()?.lock().ok()?.contains_key(&caps[1]) {
        return None;
    }
    let edge = if column < left { marker.start() } else { marker.end() };
    Some(if (left..left + width).contains(&column) {
        marker.range()
    } else {
        edge..edge
    })
}

// Convert only after selection offsets and Markdown styles have been resolved.
// Adjacent slices of one picture produce one formula, even starting mid-image.
pub(crate) fn copy_math(text: String) -> String {
    if !text.contains('\u{e000}') {
        return text;
    }
    let Some(sources) = MATH_SOURCE.get().and_then(|m| m.lock().ok()) else {
        return text;
    };
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut previous = None;
    for caps in MATH_MARKER.captures_iter(&text) {
        let key = caps.get(1).unwrap().as_str();
        let Some(source) = sources.get(key) else {
            continue;
        };
        let marker = caps.get(0).unwrap();
        let row = caps[2].parse::<usize>().unwrap();
        let gap = &text[cursor..marker.start()];
        if previous != Some((key, row)) || !gap.trim().is_empty() {
            out.push_str(gap);
            out.push_str(&source.latex);
        }
        previous = Some((key, row + 1));
        cursor = marker.end();
    }
    out.push_str(&text[cursor..]);
    out
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Input {
    Image(inline_raster::LocalImage, bool),
    Math(String),
}

// Concurrent requests for one layout share a result without holding a mutex
// while TeX runs. Plain-text sessions never initialize the cache.
type LayoutCache = BudgetCache<(Input, u16, CellSize), OnceLock<Option<String>>>;
static LAYOUTS: OnceLock<Mutex<LayoutCache>> = OnceLock::new();

#[derive(serde::Deserialize)]
struct MathRender {
    #[serde(flatten)]
    media: Media,
    selected_key: Option<String>,
}

fn cached_math(source: &str, cols: u16, cell: CellSize) -> Option<MathRender> {
    use inline_raster::cache_key;
    let cache = inline_raster::cache_directory();
    let theme = std::env::var("CODEX_INLINE_MATH_THEME").unwrap_or_default();
    let theme = theme.trim().to_lowercase();
    // The unrestricted layout also fits any pane wide enough for its raster.
    [240, cols].into_iter().find_map(|width| {
        let key = cache_key(inline_raster::math_token(&theme, width, cell, source));
        let dir = cache.join(&key);
        let hit: MathRender =
            serde_json::from_slice(&std::fs::read(dir.join("media.json")).ok()?).ok()?;
        let selected = hit.selected_key.as_ref()?;
        if !hit.media.valid_for(&key)
            || hit.media.cell != cell
            || hit.media.cols > cols
            || *selected != cache_key(format!("selected:{key}"))
        {
            return None;
        }
        let selection = cache.join(selected);
        (dir.join("image.png").is_file()
            && selection.join("image.png").is_file()
            && selection.join("media.json").is_file())
        .then_some(hit)
    })
}

pub(crate) fn render(
    kind: &str,
    source: &str,
    width: Option<usize>,
    cwd: Option<&Path>,
) -> Option<String> {
    let helper = helper()?;
    let cols = width?.saturating_sub(4).min(240);
    if cols < 28 {
        return None;
    }
    let geometry = geometry();
    let cell = geometry.cell?;
    let cols = cols as u16;
    let input = match kind {
        "image" | "pdf" => Input::Image(
            inline_raster::LocalImage::resolve(source, cwd.unwrap_or(Path::new(".")))?,
            geometry.cached() || kind == "pdf",
        ),
        "display_math" => Input::Math(source.to_owned()),
        _ => return None,
    };
    let key = (input, cols, cell);
    let slot = LAYOUTS
        .get_or_init(|| Mutex::new(LayoutCache::new(8 * 1024 * 1024)))
        .lock()
        .ok()?
        .get_or_load(&key, || Some((Arc::new(OnceLock::new()), source.len() + 1024)))?;
    slot.get_or_init(|| {
        if let Input::Image(image, direct) = &key.0 {
            return Some(media_markers(&image.prepare(cols, cell, *direct)?));
        }
        let MathRender { media, selected_key } = cached_math(source, cols, cell).or_else(|| {
            let request =
                serde_json::json!({"kind": kind, "source": source, "cols": cols, "cell": cell});
            let bytes = run_renderer(helper, "prepare", &request.to_string())?;
            serde_json::from_slice(&bytes).ok()
        })?;
        MATH_SOURCE
            .get_or_init(Default::default)
            .lock()
            .ok()?
            .entry(media.key.clone())
            .or_insert_with(|| MathSource { latex: Box::from(source), selected_key });
        Some(media_markers(&media))
    })
    .clone()
}

pub(crate) fn viewport(area: Rect, key: &str, source_rect: Option<[u32; 4]>) -> Placement {
    Placement {
        key: key.to_owned(),
        area,
        source: source_rect.map_or(Source::Cells { left: 0, top: 0 }, Source::Pixels),
        kind: PlacementKind::Viewport,
    }
}

pub(crate) fn clip_viewports(viewports: &mut Vec<Placement>, overlay: Rect) {
    if !viewports.iter().any(|view| view.area().intersects(overlay)) {
        return;
    }
    for view in std::mem::take(viewports) {
        let area = view.area();
        let covered = area.intersection(overlay);
        if covered.is_empty() {
            viewports.push(view);
            continue;
        }
        if matches!(view.kind, PlacementKind::Draft(_)) {
            continue; // A popup owns input. Never paint a full tile across it.
        }
        // Each fragment keeps the source pixels at its original screen position.
        let visible = [
            Rect::new(area.x, area.y, area.width, covered.y - area.y),
            Rect::new(area.x, covered.bottom(), area.width, area.bottom() - covered.bottom()),
            Rect::new(area.x, covered.y, covered.x - area.x, covered.height),
            Rect::new(covered.right(), covered.y, area.right() - covered.right(), covered.height),
        ];
        viewports.extend(
            visible.into_iter().filter(|rect| !rect.is_empty()).map(|rect| view.fragment(rect)),
        );
    }
}

fn media_markers(media: &Media) -> String {
    use std::fmt::Write as _;
    // Two three-byte delimiters, the ASCII payload and a line break.
    let mut out = String::with_capacity(usize::from(media.rows) * (media.key.len() + 14));
    for row in 0..media.rows {
        if row != 0 {
            out.push('\n');
        }
        write!(out, "\u{e000}{}:{row:02}:{}\u{e001}", media.key, media.cols)
            .expect("write marker to String");
    }
    out
}

pub(crate) fn append_image_lines(
    lines: &mut Vec<ratatui::text::Line<'static>>,
    source: &str,
    width: u16,
) {
    if let Some(markers) = render("image", source, Some(usize::from(width)), None) {
        lines.push(ratatui::text::Line::default());
        lines.extend(markers.lines().map(|row| ratatui::text::Line::from(format!("  {row}"))));
    }
}
/// Each source owns its worker. Replacing the source drops the old receiver,
/// so late replies cannot overwrite a newer draft or resize the editor.
#[derive(Default)]
pub(crate) struct FormulaPreview {
    source: Option<Arc<str>>,
    worker: std::cell::RefCell<crate::transcript_image::background::ImageLoader<FormulaTile>>,
    ready: Option<FormulaTile>,
}

struct FormulaTile {
    cols: u16,
    placement: Option<Placement>,
}

impl FormulaPreview {
    // Poll once before layout. Measurement and painting must agree on height.
    pub(crate) fn update(&mut self, source: Option<&str>) {
        if self.source.as_deref() != source {
            *self = Self { source: source.map(Arc::from), ..Self::default() };
        } else if let Some(tile) = self.worker.get_mut().poll() {
            self.ready = Some(tile);
        }
    }

    pub(crate) fn tile(&self, width: u16) -> Option<&Placement> {
        self.ready.as_ref().filter(|tile| tile.cols == width.min(240))?.placement.as_ref()
    }

    pub(crate) fn request(
        &self,
        width: u16,
        cell: (u32, u32),
        protocol: crate::pets::ImageProtocol,
        frames: &crate::tui::FrameRequester,
    ) {
        let Some(source) = &self.source else { return };
        let cols = width.min(240);
        if cols < 8 || self.ready.as_ref().is_some_and(|tile| tile.cols == cols) {
            return;
        }
        let mut worker = self.worker.borrow_mut();
        if worker.is_loading() {
            return;
        }
        let source = Arc::clone(source);
        let cell = [cell.0 as u16, cell.1 as u16];
        // ImageLoader checks for a dropped receiver before running TeX.
        worker.start(
            frames,
            async {
                tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                true
            },
            move || FormulaTile { cols, placement: draft_math(&source, cols, cell, protocol) },
        );
    }
}

fn run_renderer(helper: &std::ffi::OsStr, mode: &str, request: &str) -> Option<Vec<u8>> {
    let mut child = Command::new("python3")
        .arg(helper)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take()?.write_all(request.as_bytes());
    let output = child.wait_with_output().ok()?;
    sent.ok()?;
    output.status.success().then_some(output.stdout)
}

fn draft_math(
    source: &str,
    cols: u16,
    cell: CellSize,
    protocol: crate::pets::ImageProtocol,
) -> Option<Placement> {
    let request = serde_json::json!({"source":source, "cols":cols, "cell":cell});
    let png = run_renderer(helper()?, "draft", &request.to_string())?;
    // Kitty accepts the helper's PNG directly. Only SIXEL needs decoded pixels.
    let reader =
        image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png);
    let (w, h) = reader.into_dimensions().ok()?;
    let [cw, ch] = cell.map(u32::from);
    if w == 0 || h == 0 || w > cw * u32::from(cols) || h > ch * 6 || w % cw != 0 || h % ch != 0 {
        return None;
    }
    let area = Rect::new(0, 0, (w / cw) as u16, (h / ch) as u16);
    if protocol == crate::pets::ImageProtocol::Sixel {
        let rgb =
            image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?.into_rgb8();
        Placement::draft_sixel(area, &rgb, cell)
    } else {
        Some(Placement::draft_packet(area, Source::Pixels([0, 0, w, h]), png))
    }
}

fn selection_cell(cell: &Cell, style: ratatui::style::Style) -> bool {
    use ratatui::style::{Color, Modifier};
    cell.modifier.contains(Modifier::REVERSED)
        || (style.bg.is_some_and(|bg| bg != Color::Reset && cell.bg == bg)
            && style.fg == Some(cell.fg)
            && cell.modifier.contains(style.add_modifier))
}

pub(crate) fn prepare(buffer: &mut Buffer) -> Vec<Placement> {
    if buffer.area.is_empty() || LAYOUTS.get().is_none() || helper().is_none() {
        return Vec::new();
    }
    scan_with_style(buffer, crate::style::selection_style())
}

// A marker contains a fixed-width hex key, a row and one to three width digits.
// Only single-byte cells are valid here, so byte offsets equal terminal offsets.
fn marker_fields<'a>(cells: &[Cell], bytes: &'a mut [u8; 23]) -> Option<(&'a str, u16, u16)> {
    if !(21..=23).contains(&cells.len()) {
        return None;
    }
    for (byte, cell) in bytes.iter_mut().zip(cells) {
        let [value] = cell.symbol().as_bytes() else { return None };
        *byte = *value;
    }
    if bytes[16] != b':' || bytes[19] != b':' || !bytes[..16].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..cells.len()]).ok()?;
    let row = text[17..19].parse().ok()?;
    let cols = text[20..].parse().ok()?;
    (row < 30 && (1..=240).contains(&cols)).then_some((&text[..16], row, cols))
}

fn scan_with_style(buffer: &mut Buffer, selection: ratatui::style::Style) -> Vec<Placement> {
    let area = buffer.area;
    let mut result: Vec<Placement> = Vec::new();
    // Ratatui already reserves continuation cells for wide glyphs. Measuring
    // concatenated symbols counts those cells twice, shifting the next pane.
    let mut marker = [0; 23];
    let mut selected = Vec::new();
    for (offset, row) in buffer.content.chunks_exact_mut(usize::from(area.width)).enumerate() {
        let y = area.y + offset as u16;
        let mut cursor = 0;
        while let Some(delta) = row[cursor..].iter().position(|cell| cell.symbol() == "\u{e000}") {
            let start = cursor + delta;
            cursor = start + 1;
            // Only inspect the bounded ASCII payload emitted by media_markers.
            let Some(len) =
                row[cursor..].iter().take(24).position(|cell| cell.symbol() == "\u{e001}")
            else {
                continue;
            };
            let Some((key, top, cols)) = marker_fields(&row[cursor..cursor + len], &mut marker)
            else {
                continue;
            };
            let x = area.x + start as u16;
            let width = cols.min(area.right() - x);
            // Mouse drags reverse glyphs. Themed block selection paints a fill.
            let marker_end = start + len + 2;
            let highlighted = row[start..marker_end].iter().any(|c| selection_cell(c, selection));
            if highlighted
                && row
                    .get(marker_end)
                    .is_some_and(|c| c.symbol() == " " && selection_cell(c, selection))
            {
                row[marker_end].reset();
            }
            cursor = marker_end.max(start + usize::from(width));
            for cell in &mut row[start..cursor] {
                cell.reset();
            }
            let index = if let Some(index) = result.iter().rposition(|previous| {
                previous.area.x == x
                    && previous.area.bottom() == y
                    && previous.area.width == width
                    && previous.key == key
                    && matches!(
                        previous.source,
                        Source::Cells { left: 0, top: first } if first + previous.area.height == top
                    )
            }) {
                result[index].area.height += 1;
                index
            } else {
                result.push(Placement {
                    key: key.to_owned(),
                    area: Rect::new(x, y, width, 1),
                    source: Source::Cells { left: 0, top },
                    kind: PlacementKind::Transcript,
                });
                result.len() - 1
            };
            if highlighted && selected.last() != Some(&index) {
                selected.push(index);
            }
        }
    }
    // One selected row copies the entire formula. Switch only that
    // occurrence after merging all visible rows, preserving the copy key.
    if !selected.is_empty()
        && let Some(sources) = MATH_SOURCE.get().and_then(|m| m.lock().ok())
    {
        for index in selected {
            let placement = &mut result[index];
            if let Some(key) = sources.get(&placement.key).and_then(|m| m.selected_key.as_ref()) {
                placement.key.clone_from(key);
            }
        }
    }
    result
}

// Layouts, rasters and SIXEL packets each have a separate byte limit.
// Eviction and recency updates use the workspace LRU without scanning the map.
struct BudgetCache<K, V: ?Sized> {
    entries: LruCache<K, (Arc<V>, usize)>,
    bytes: usize,
    limit: usize,
}

impl<K: Eq + Hash + Clone, V: ?Sized> BudgetCache<K, V> {
    fn new(limit: usize) -> Self {
        Self { entries: LruCache::unbounded(), bytes: 0, limit }
    }

    fn get_or_load(
        &mut self,
        key: &K,
        load: impl FnOnce() -> Option<(Arc<V>, usize)>,
    ) -> Option<Arc<V>> {
        if let Some((value, _)) = self.entries.get(key) {
            return Some(Arc::clone(value));
        }
        let (value, size) = load()?;
        if size <= self.limit {
            while self.bytes + size > self.limit || self.entries.len() >= 256 {
                let (_, (_, removed)) = self.entries.pop_lru()?;
                self.bytes -= removed;
            }
            self.entries.put(key.clone(), (Arc::clone(&value), size));
            self.bytes += size;
        }
        Some(value)
    }
}
