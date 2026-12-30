//! Local IEEE math and image painting for the owned Codex transcript.
use crate::inline_raster::{self, CellSize, Metadata as Media, Raster};
use lru::LruCache;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
#[path = "inline_kitty.rs"]
mod kitty;
pub(crate) use kitty::{filter_probe, set_wake, take_recheck};

mod paint;
mod terminal;

pub(crate) use paint::{cleanup, dirty_exposed, prepare_paint, rows_changed};
use terminal::enabled;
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
        let cell = [image.cell_width as u16, image.cell_height as u16];
        Self::draft_tile(area, &pixels, cell, image.protocol)
    }

    fn draft_tile(
        area: Rect,
        pixels: &image::RgbImage,
        cell: CellSize,
        protocol: crate::pets::ImageProtocol,
    ) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let (source, packet) = if protocol == crate::pets::ImageProtocol::Sixel {
            let sixel = Raster::new(pixels, cell).slice(0, 0, area.width, area.height, true)?;
            (Source::Cells { left: 0, top: 0 }, sixel)
        } else {
            let mut png = std::io::Cursor::new(Vec::new());
            pixels.write_to(&mut png, image::ImageFormat::Png).ok()?;
            (Source::Pixels([0, 0, pixels.width(), pixels.height()]), png.into_inner())
        };
        Some(Self {
            key: format!("draft-{:x}", Sha256::digest(&packet)),
            area,
            source,
            kind: PlacementKind::Draft(packet.into()),
        })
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
    selected_key: String,
}
static MATH_SOURCE: OnceLock<Mutex<HashMap<String, MathSource>>> = OnceLock::new();

// The key and row are zero-width variation selectors attached to the first cell.
// One glyph per column, with zero-width breaks on both sides for adjacent prose.
const SELECTOR: u32 = 0xe0100;
const HEADER: usize = 3 + 17 * 4; // Start glyph, row and 16 key bytes encoded as selectors.

fn marker_fields(symbol: &str) -> Option<([u8; 16], u16)> {
    let mut chars = symbol.strip_prefix('\u{e000}')?.chars();
    let mut byte = || u8::try_from((chars.next()? as u32).checked_sub(SELECTOR)?).ok();
    let row = byte()?;
    let mut key = [0; 16];
    for b in &mut key {
        *b = byte()?;
    }
    (row < 30 && chars.next().is_none() && key.iter().all(u8::is_ascii_hexdigit))
        .then_some((key, row.into()))
}

fn markers(text: &str) -> impl Iterator<Item = (Range<usize>, [u8; 16], u16, usize)> {
    let mut cursor = 0;
    text.match_indices('\u{e000}').filter_map(move |(i, _)| {
        let (key, row) = marker_fields(text.get(i..i + HEADER)?)?;
        let rest = &text[i + HEADER..];
        let tail = rest.trim_start_matches('\u{e001}');
        let width = 1 + (rest.len() - tail.len()) / '\u{e001}'.len_utf8();
        let start = text[cursor..i].strip_suffix('\u{200b}').map_or(i, |s| cursor + s.len());
        cursor = text.len() - tail.strip_prefix('\u{200b}').unwrap_or(tail).len();
        Some((start..cursor, key, row, width))
    })
}

pub(crate) fn math_hit(line: &str, column: usize) -> Option<Range<usize>> {
    let (mut byte, mut left) = (0, 0);
    for (span, _, _, width) in markers(line) {
        left += crate::width::display_width(&line[byte..span.start]);
        if column < left + width {
            return (column >= left).then_some(span);
        }
        left += width;
        byte = span.end;
    }
    None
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
    for (span, key, row, _) in markers(&text) {
        let Ok(id) = std::str::from_utf8(&key) else { continue };
        let Some(source) = sources.get(id) else { continue };
        let gap = &text[cursor..span.start];
        if previous != Some((key, row)) || !gap.trim().is_empty() {
            out.push_str(gap);
            out.push_str(&source.latex);
        }
        previous = Some((key, row + 1));
        cursor = span.end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Input {
    Image(inline_raster::LocalImage, bool),
    Math(Box<str>),
}

// Concurrent requests for one layout share a result without holding a mutex
// while TeX runs. Plain-text sessions never initialize the cache.
type LayoutCache = BudgetCache<(Input, u16, CellSize), OnceLock<Option<String>>>;
static LAYOUTS: OnceLock<Mutex<LayoutCache>> = OnceLock::new();

pub(crate) fn render(
    kind: &str,
    source: &str,
    width: Option<usize>,
    cwd: Option<&Path>,
) -> Option<String> {
    enabled().then_some(())?;
    let cols = width?.checked_sub(4)?.min(240) as u16;
    let geometry = geometry();
    let cell = geometry.cell?;
    let input = match kind {
        "image" | "pdf" => Input::Image(
            inline_raster::LocalImage::resolve(source, cwd.unwrap_or(Path::new(".")))?,
            geometry.cached() || kind == "pdf",
        ),
        "math" if cols > 0 => Input::Math(source.into()),
        _ => return None,
    };
    let key = (input, cols, cell);
    let slot = LAYOUTS
        .get_or_init(|| Mutex::new(LayoutCache::new(8 * 1024 * 1024)))
        .lock()
        .ok()?
        .get_or_load(&key, || Some((Arc::new(OnceLock::new()), source.len() + 1024)))?;
    slot.get_or_init(|| {
        let latex = match key.0 {
            Input::Image(image, direct) => {
                return Some(media_markers(&image.prepare(cols, cell, direct)?));
            }
            Input::Math(latex) => latex,
        };
        let media = inline_raster::math::render(&latex, cols, cell)?;
        let markers = media_markers(&media);
        let selected_key = media.selected_key?;
        MATH_SOURCE
            .get_or_init(Default::default)
            .lock()
            .ok()?
            .entry(media.key)
            .or_insert(MathSource { latex, selected_key });
        Some(markers)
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
    let selector = |byte: u8| char::from_u32(SELECTOR + u32::from(byte)).unwrap();
    let row_bytes = HEADER + 3 * usize::from(media.cols) + 4; // Padding, two breaks and newline.
    let mut out = String::with_capacity(row_bytes * usize::from(media.rows));
    out.push_str("\u{200b}\u{e000}");
    out.push(selector(0));
    let suffix = out.len();
    out.extend(media.key.bytes().map(selector));
    out.extend(std::iter::repeat_n('\u{e001}', usize::from(media.cols - 1)));
    out.push('\u{200b}');
    let suffix = suffix..out.len();
    for row in 1..media.rows {
        out.push_str("\n\u{200b}\u{e000}");
        out.push(selector(row as u8));
        out.extend_from_within(suffix.clone());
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

fn draft_math(
    source: &str,
    cols: u16,
    cell: CellSize,
    protocol: crate::pets::ImageProtocol,
) -> Option<Placement> {
    enabled().then_some(())?;
    let pixels = inline_raster::math::draft(source, cols, cell)?;
    let [cw, ch] = cell.map(u32::from);
    let area = Rect::new(0, 0, (pixels.width() / cw) as u16, (pixels.height() / ch) as u16);
    Placement::draft_tile(area, &pixels, cell, protocol)
}

fn selection_cell(cell: &Cell, style: ratatui::style::Style) -> bool {
    use ratatui::style::{Color, Modifier};
    cell.modifier.contains(Modifier::REVERSED)
        || (style.bg.is_some_and(|bg| bg != Color::Reset && cell.bg == bg)
            && style.fg == Some(cell.fg)
            && cell.modifier.contains(style.add_modifier))
}

pub(crate) fn prepare(buffer: &mut Buffer) -> Vec<Placement> {
    if buffer.area.is_empty() || LAYOUTS.get().is_none() || !enabled() {
        return Vec::new();
    }
    scan_with_style(buffer, crate::style::selection_style())
}

fn scan_with_style(buffer: &mut Buffer, selection: ratatui::style::Style) -> Vec<Placement> {
    let area = buffer.area;
    let mut result: Vec<Placement> = Vec::new();
    // Ratatui already reserves continuation cells for wide glyphs. Measuring
    // concatenated symbols counts those cells twice, shifting the next pane.
    let mut selected = Vec::new();
    for (offset, row) in buffer.content.chunks_exact_mut(usize::from(area.width)).enumerate() {
        let y = area.y + offset as u16;
        let mut cursor = 0;
        while let Some(delta) =
            row[cursor..].iter().position(|c| c.symbol().starts_with('\u{e000}'))
        {
            let start = cursor + delta;
            cursor = start + 1;
            let Some((key, top)) = marker_fields(row[start].symbol()) else { continue };
            cursor += row[cursor..].iter().take_while(|c| c.symbol() == "\u{e001}").count();
            let x = area.x + start as u16;
            let width = (cursor - start) as u16;
            let highlighted = row[start..cursor].iter().any(|c| selection_cell(c, selection));
            for cell in &mut row[start..cursor] {
                cell.reset();
            }
            let index = if top > 0 && let Some(index) = result.iter().rposition(|previous| {
                previous.area.x == x
                    && previous.area.bottom() == y
                    && previous.area.width == width
                    && previous.key.as_bytes() == key
                    && matches!(
                        previous.source,
                        Source::Cells { left: 0, top: first } if first + previous.area.height == top
                    )
            }) {
                result[index].area.height += 1;
                index
            } else {
                result.push(Placement {
                    key: String::from_utf8(key.to_vec()).expect("validated hex key"),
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
            if let Some(source) = sources.get(&placement.key) {
                placement.key.clone_from(&source.selected_key);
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
