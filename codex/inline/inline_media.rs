//! Local IEEE math and image painting for the owned Codex transcript.
use crate::inline_raster::{self, CellSize, Metadata as Media, Raster};
use ratatui::buffer::Buffer;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use std::collections::HashMap;
use std::hash::Hash;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
#[path = "inline_kitty.rs"]
mod kitty;
pub(crate) use kitty::{filter_probe, set_wake};

static OBSERVER: OnceLock<GeometryObserver> = OnceLock::new();

pub(crate) fn set_focused(focused: bool) {
    // Mark the snapshot stale before a focus callback can request a frame.
    if let Some(observer) = OBSERVER.get() {
        let mut state = observer.state.lock().unwrap_or_else(|e| e.into_inner());
        state.requested = state.requested.wrapping_add(1);
        drop(state);
        kitty::set_focused(focused);
        let _ = observer.refresh.try_send(());
    } else {
        kitty::set_focused(focused);
    }
}

pub(crate) fn defer_focus_frame() -> bool {
    ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        && kitty::focused()
        && OBSERVER.get().is_some_and(|observer| {
            let state = observer.state.lock().unwrap_or_else(|e| e.into_inner());
            state.geometry.cached() && state.requested != state.ready
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    Cells { left: u16, top: u16 },
    Pixels([u32; 4]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PlacementKind {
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

    fn can_replace(&self, next: &Self) -> bool {
        if self.kind == PlacementKind::Transcript || next.kind == PlacementKind::Transcript {
            return false;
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
            Source::Cells { left, top } => Source::Cells {
                left: left + dx,
                top: top + dy,
            },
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

static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn set_active(active: bool) {
    ACTIVE.store(active, std::sync::atomic::Ordering::Relaxed);
    if active
        && std::env::var("CODEX_INLINE_MEDIA").ok().as_deref() == Some("1")
        && geometry().cached()
    {
        if let Ok(pane) = std::env::var("TMUX_PANE") {
            let allowed =
                tmux_output(&["set-option", "-p", "-t", &pane, "allow-passthrough", "all"])
                    .is_some_and(|o| o.status.success());
            let limit = tmux_output(&["show-options", "-s", "-v", "input-buffer-size"])
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| s.trim().parse::<usize>().ok());
            let bounded = limit.is_some_and(|n| n >= 32 * 1024 * 1024)
                || tmux_output(&["set-option", "-s", "input-buffer-size", "33554432"])
                    .is_some_and(|o| o.status.success());
            if !allowed || !bounded {
                kitty::invalidate_changed_client(None);
            }
        }
    }
}
fn helper() -> Option<std::ffi::OsString> {
    (ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        && std::env::var("CODEX_INLINE_MEDIA").ok().as_deref() == Some("1"))
    .then(|| std::env::var_os("CODEX_INLINE_RENDERER"))
    .flatten()
}

// Layouts can outlive the raster cache. Keep TeX in this process only, keyed
// by the renderer identity (including delimiters), never in the terminal grid.
static MATH_SOURCE: OnceLock<Mutex<HashMap<String, Box<str>>>> = OnceLock::new();

fn math_marker() -> &'static regex_lite::Regex {
    static RE: OnceLock<regex_lite::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex_lite::Regex::new("\u{e000}([0-9a-f]{16}):([0-9]{2}):([0-9]{1,3})\u{e001}").unwrap()
    })
}

// An image may extend well beyond the last character of its hidden marker.
// Select the whole marker even if both drag endpoints are in that extension.
pub(crate) fn math_hit(line: &str, column: usize) -> Option<std::ops::Range<usize>> {
    if !line.contains('\u{e000}') {
        return None;
    }
    let caps = math_marker().captures(line)?;
    let marker = caps.get(0)?;
    let left = unicode_width::UnicodeWidthStr::width(&line[..marker.start()]);
    let width = caps[3].parse::<usize>().ok()?;
    if !MATH_SOURCE.get()?.lock().ok()?.contains_key(&caps[1]) {
        return None;
    }
    let edge = if column < left {
        marker.start()
    } else {
        marker.end()
    };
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
    for caps in math_marker().captures_iter(&text) {
        let key = caps.get(1).unwrap().as_str();
        let Some(source) = sources.get(key) else {
            continue;
        };
        let marker = caps.get(0).unwrap();
        let row = caps[2].parse::<usize>().unwrap();
        let gap = &text[cursor..marker.start()];
        if previous != Some((key, row)) || !gap.trim().is_empty() {
            out.push_str(gap);
            out.push_str(source);
        }
        previous = Some((key, row + 1));
        cursor = marker.end();
    }
    out.push_str(&text[cursor..]);
    out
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
    let request = serde_json::json!({"kind":kind,"source":source,"cols":cols,
        "cwd":cwd.and_then(Path::to_str).unwrap_or(".")})
    .to_string();
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Media>>>> = OnceLock::new();
    let mut cache_key = format!("{request}:{cell:?}:{}", geometry.cached());
    if matches!(kind, "image" | "pdf") {
        let path = inline_raster::local_path(source, cwd.unwrap_or(Path::new(".")))?;
        if let Ok(meta) = path.metadata() {
            cache_key.push_str(&format!("{:?}:{}", meta.modified(), meta.len()));
        }
    }
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if cache.len() > 256 {
        cache.clear();
    }
    let media = cache
        .entry(cache_key)
        .or_insert_with(|| {
            if matches!(kind, "image" | "pdf") {
                // PDF pages are already encoded by Poppler. Both painters can
                // consume JPEG directly; avoid resizing and re-encoding PNG on
                // the UI thread even when the terminal uses native SIXEL.
                return (if geometry.cached() || kind == "pdf" {
                    inline_raster::prepare_cached_image
                } else {
                    inline_raster::prepare_image
                })(source, cwd.unwrap_or(Path::new(".")), cols as u16, cell);
            }
            if kind != "display_math" {
                return None;
            }
            let mut child = Command::new("python3")
                .arg(helper)
                .arg("prepare")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            child.stdin.take()?.write_all(request.as_bytes()).ok()?;
            let output = child.wait_with_output().ok()?;
            if !output.status.success() {
                return None;
            }
            let media = serde_json::from_slice::<Media>(&output.stdout).ok()?;
            // Register once per cache miss, never lock the source map on redraw.
            MATH_SOURCE
                .get_or_init(Default::default)
                .lock()
                .ok()?
                .entry(media.key.clone())
                .or_insert_with(|| Box::from(source));
            Some(media)
        })
        .as_ref()?;
    Some(media_markers(media))
}

pub(crate) fn pdf_geometry() -> Option<(CellSize, bool)> {
    helper()?;
    let geometry = geometry();
    Some((geometry.cell?, geometry.cached()))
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
        // Each fragment keeps the source pixels at its original screen position.
        let visible = [
            Rect::new(area.x, area.y, area.width, covered.y - area.y),
            Rect::new(
                area.x,
                covered.bottom(),
                area.width,
                area.bottom() - covered.bottom(),
            ),
            Rect::new(area.x, covered.y, covered.x - area.x, covered.height),
            Rect::new(
                covered.right(),
                covered.y,
                area.right() - covered.right(),
                covered.height,
            ),
        ];
        viewports.extend(
            visible
                .into_iter()
                .filter(|rect| !rect.is_empty())
                .map(|rect| view.fragment(rect)),
        );
    }
}

pub(crate) fn media_markers(media: &Media) -> String {
    (0..media.rows)
        .map(|row| format!("\u{e000}{}:{row:02}:{}\u{e001}", media.key, media.cols))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn prepare(buffer: &mut Buffer) -> Vec<Placement> {
    if helper().is_none() {
        return Vec::new();
    }
    scan(buffer)
}

pub(crate) fn append_image_lines(
    lines: &mut Vec<ratatui::text::Line<'static>>,
    source: &str,
    width: u16,
) {
    if let Some(markers) = render("image", source, Some(usize::from(width)), None) {
        lines.push(ratatui::text::Line::default());
        lines.extend(
            markers
                .lines()
                .map(|row| ratatui::text::Line::from(format!("  {row}"))),
        );
    }
}
fn scan(buffer: &mut Buffer) -> Vec<Placement> {
    let area = buffer.area;
    let mut result: Vec<Placement> = Vec::new();
    if area.is_empty() {
        return result;
    }
    // Ratatui already reserves continuation cells for wide glyphs. Measuring
    // concatenated symbols counts those cells twice, shifting the next pane.
    let mut marker = String::new();
    for (offset, row) in buffer
        .content
        .chunks_exact_mut(usize::from(area.width))
        .enumerate()
    {
        let y = area.y + offset as u16;
        let mut cursor = 0;
        while let Some(delta) = row[cursor..]
            .iter()
            .position(|cell| cell.symbol() == "\u{e000}")
        {
            let start = cursor + delta;
            cursor = start + 1;
            // Only inspect the bounded ASCII payload emitted by media_markers.
            let Some(len) = row[cursor..]
                .iter()
                .take(24)
                .position(|cell| cell.symbol() == "\u{e001}")
            else {
                continue;
            };
            if !(21..=23).contains(&len) {
                continue;
            }
            marker.clear();
            for cell in &row[cursor..cursor + len] {
                let symbol = cell.symbol();
                if symbol.len() != 1 || !symbol.is_ascii() {
                    break;
                }
                marker.push_str(symbol);
            }
            if marker.len() != len || marker.as_bytes()[16] != b':' || marker.as_bytes()[19] != b':'
            {
                continue;
            }
            let key = &marker[..16];
            let (Ok(top), Ok(cols)) = (marker[17..19].parse::<u16>(), marker[20..].parse::<u16>())
            else {
                continue;
            };
            if !key.bytes().all(|c| c.is_ascii_hexdigit())
                || top >= 30
                || !(1..=240).contains(&cols)
            {
                continue;
            }
            let x = area.x + start as u16;
            let width = cols.min(area.right() - x);
            cursor = start + (len + 2).max(usize::from(width));
            for cell in &mut row[start..cursor] {
                cell.reset();
            }
            if let Some(previous) = result.iter_mut().rev().find(|previous| {
                previous.area.x == x
                    && previous.area.bottom() == y
                    && previous.area.width == width
                    && previous.key == key
                    && matches!(
                        previous.source,
                        Source::Cells { left: 0, top: first } if first + previous.area.height == top
                    )
            }) {
                previous.area.height += 1;
            } else {
                result.push(Placement {
                    key: key.to_owned(),
                    area: Rect::new(x, y, width, 1),
                    source: Source::Cells { left: 0, top },
                    kind: PlacementKind::Transcript,
                });
            }
        }
    }
    result
}

#[cfg(test)]
mod viewport_tests {
    use super::*;

    #[test]
    fn partial_and_repeated_formula_selections_preserve_source() {
        let source = r"\[\frac{a_1}{b^2}\]";
        let media = Media {
            key: "8499deeceeaa4321".into(),
            cols: 42,
            rows: 3,
            cell: [8, 16],
        };
        MATH_SOURCE
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(media.key.clone(), Box::from(source));
        let markers = media_markers(&media);
        let middle = markers.lines().nth(1).unwrap();
        assert_eq!(math_hit(middle, 40), Some(0..middle.len()));
        assert_eq!(math_hit(middle, 42), Some(middle.len()..middle.len()));
        assert_eq!(copy_math(middle.to_owned()), source);
        assert_eq!(
            copy_math(format!("앞\n{markers}\n{markers}\n뒤")),
            format!("앞\n{source}\n{source}\n뒤")
        );
        let image = "\u{e000}eeeeeeeeeeeeeeee:00:12\u{e001}";
        assert_eq!(math_hit(image, 1), None);
        assert_eq!(copy_math(image.to_owned()), image);
    }

    #[test]
    fn wide_text_in_the_left_pane_does_not_split_a_right_pane_formula() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 172, 2));
        let media = Media {
            key: "22c0c87112b62c14".into(),
            cols: 47,
            rows: 2,
            cell: [22, 48],
        };
        buffer.set_string(0, 0, "직접비교한결과는아닙니다", ratatui::style::Style::default());
        for (y, line) in media_markers(&media).lines().enumerate() {
            buffer.set_string(100, y as u16, line, ratatui::style::Style::default());
            buffer[(147, y as u16)].set_symbol("|");
        }
        let placements = scan(&mut buffer);
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].area, Rect::new(100, 0, 47, 2));
        for y in 0..2 {
            assert!((100..147).all(|x| buffer[(x, y)].symbol() == " "));
            assert_eq!(buffer[(147, y)].symbol(), "|");
        }
    }

    #[test]
    fn both_panes_merge_visible_rows_even_with_an_offset_and_clipped_edge() {
        let mut buffer = Buffer::empty(Rect::new(5, 7, 70, 2));
        for y in 7..9 {
            for x in [5, 45] {
                let line = format!("\u{e000}0123456789abcdef:0{}:32\u{e001}", y - 4);
                buffer.set_string(x, y, line, ratatui::style::Style::default());
            }
        }
        let placements = scan(&mut buffer);
        assert_eq!(placements.len(), 2);
        assert_eq!(placements[0].area, Rect::new(5, 7, 32, 2));
        assert_eq!(placements[1].area, Rect::new(45, 7, 30, 2));
        assert_eq!(placements[1].source, Source::Cells { left: 0, top: 3 });
    }

    #[test]
    fn popup_crops_only_the_covered_cells_and_keeps_the_original_source_offsets() {
        let area = Rect::new(20, 2, 15, 12);
        let overlay = Rect::new(23, 6, 8, 5);
        let key = "0123456789abcdef";
        let unrelated = viewport(Rect::new(0, 2, 10, 6), key, None);

        for source in [None, Some([60, 50, 150, 120])] {
            let mut placements = vec![viewport(area, key, source), unrelated.clone()];
            clip_viewports(&mut placements, overlay);

            let expected = [
                (Rect::new(20, 2, 15, 4), [0, 0], [60, 50, 150, 40]),
                (Rect::new(20, 11, 15, 3), [0, 9], [60, 140, 150, 30]),
                (Rect::new(20, 6, 3, 5), [0, 4], [60, 90, 30, 50]),
                (Rect::new(31, 6, 4, 5), [11, 4], [170, 90, 40, 50]),
            ];
            assert_eq!(placements.len(), 5);
            for (placement, (area, [left, top], crop)) in placements.iter().zip(expected) {
                assert_eq!(placement.area(), area);
                assert_eq!(
                    placement.source,
                    source.map_or(Source::Cells { left, top }, |_| Source::Pixels(crop)),
                );
                assert_eq!(placement.kind, PlacementKind::Fragment);
            }
            assert_eq!(placements[4], unrelated);
            clip_viewports(&mut placements, area);
            assert_eq!(placements, [unrelated.clone()]);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Geometry {
    cell: Option<CellSize>,
    tmux: bool,
    kitty: Option<kitty::Context>,
}

struct GeometryObserver {
    state: Arc<Mutex<GeometrySnapshot>>,
    refresh: std::sync::mpsc::SyncSender<()>,
}

struct GeometrySnapshot {
    geometry: Geometry,
    requested: u64,
    ready: u64,
}

impl GeometryObserver {
    fn new() -> Self {
        let initial = tmux_geometry().unwrap_or(Geometry {
            cell: environment_cell(),
            tmux: true,
            kitty: None,
        });
        let state = Arc::new(Mutex::new(GeometrySnapshot {
            geometry: initial,
            requested: 0,
            ready: 0,
        }));
        let background = Arc::clone(&state);
        let (refresh, requests) = std::sync::mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("inline-cell-size".into())
            .spawn(move || {
                loop {
                    // Focus events coalesce and refresh immediately. The timeout
                    // recovers from native tmux redraws and missed focus events.
                    let _ = requests.recv_timeout(std::time::Duration::from_millis(500));
                    while requests.try_recv().is_ok() {}
                    let request = background
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .requested;
                    let next = tmux_geometry().unwrap_or(Geometry {
                        cell: None,
                        tmux: true,
                        kitty: None,
                    });
                    let mut state = background.lock().unwrap_or_else(|e| e.into_inner());
                    if request != state.requested {
                        continue;
                    }
                    kitty::invalidate_changed_client(next.kitty);
                    state.geometry = next;
                    state.ready = request;
                    drop(state);
                    if ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
                        kitty::tick();
                    }
                }
            });
        Self { state, refresh }
    }

    fn snapshot(&self) -> Geometry {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .geometry
    }
}

impl Geometry {
    pub(crate) fn cached(self) -> bool {
        self.kitty.is_some_and(kitty::Context::confirmed)
    }
}

pub(crate) fn probe_query() -> Vec<u8> {
    kitty::probe_query(geometry().kitty)
}
pub(crate) fn observe_probe(bytes: &[u8]) -> bool {
    kitty::observe_probe(bytes, geometry().kitty)
}

fn cell_from_window(size: crossterm::terminal::WindowSize) -> Option<CellSize> {
    if size.columns == 0
        || size.rows == 0
        || size.width % size.columns != 0
        || size.height % size.rows != 0
    {
        return None;
    }
    let cell = [size.width / size.columns, size.height / size.rows];
    inline_raster::valid_cell(cell).then_some(cell)
}

fn environment_cell() -> Option<CellSize> {
    let cell = [
        std::env::var("CODEX_INLINE_CELL_WIDTH")
            .ok()?
            .parse()
            .ok()?,
        std::env::var("CODEX_INLINE_CELL_HEIGHT")
            .ok()?
            .parse()
            .ok()?,
    ];
    inline_raster::valid_cell(cell).then_some(cell)
}

fn tmux_output(args: &[&str]) -> Option<std::process::Output> {
    use std::time::{Duration, Instant};
    // Never inherit stdin: tmux clears O_NONBLOCK on the shared description.
    let mut child = Command::new("tmux")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    child.wait_with_output().ok()
}

fn tmux_geometry() -> Option<Geometry> {
    let pane = std::env::var("TMUX_PANE").ok()?;
    if !pane.starts_with('%') || pane.len() < 2 || !pane[1..].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let output = tmux_output(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{client_cell_width}|#{client_cell_height}|#{sixel_support}|#{client_termfeatures}|#{client_termtype}|#{session_attached}|#{window_linked}|#{window_active}|#{pane_in_mode}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_width}|#{window_height}|#{client_width}|#{client_height}|#{status}|#{status-position}|#{client_tty}|#{client_pid}|#{pane_active}|#{client_flags}|#{allow-passthrough}",
    ])?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    let parts: Vec<_> = text.trim().split('|').collect();
    if parts.len() != 24 {
        return None;
    }
    let cell = [parts[0].parse().ok()?, parts[1].parse().ok()?];
    let native = parts[2] == "1" && parts[3].split(',').any(|f| f == "sixel");
    let kitty = kitty::Context::parse(&parts[4..]);
    Some(Geometry {
        cell: ((native || kitty.is_some()) && inline_raster::valid_cell(cell)).then_some(cell),
        tmux: true,
        kitty,
    })
}

pub(crate) fn geometry() -> Geometry {
    let tmux = std::env::var_os("TMUX").is_some_and(|s| !s.is_empty());
    if tmux {
        // Query tmux in the observer: its pane ioctl can keep stale pixels
        // after reattach. Drawing reads only the latest in-memory snapshot.
        let mut geometry = OBSERVER.get_or_init(GeometryObserver::new).snapshot();
        if let Some(context) = &mut geometry.kitty {
            context.visible &= kitty::focused();
        }
        return geometry;
    }
    let cell = crossterm::terminal::window_size()
        .ok()
        .and_then(cell_from_window)
        .or_else(environment_cell)
        .or(Some([8, 16]));
    Geometry {
        cell,
        tmux,
        kitty: None,
    }
}

// Bounded LRU caches retain complete indexed rasters and encoded visible
// slices. Arc hits neither copy image bytes nor touch files/start processes.
struct BudgetCache<K, V: ?Sized> {
    entries: HashMap<K, (Arc<V>, usize, u64)>,
    bytes: usize,
    clock: u64,
    limit: usize,
}
impl<K: Eq + Hash + Clone, V: ?Sized> BudgetCache<K, V> {
    fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            clock: 0,
            limit,
        }
    }
    fn get(&mut self, key: &K) -> Option<Arc<V>> {
        let entry = self.entries.get_mut(key)?;
        self.clock += 1;
        entry.2 = self.clock;
        Some(Arc::clone(&entry.0))
    }
    fn insert(&mut self, key: K, value: Arc<V>, bytes: usize) {
        if bytes > self.limit {
            return;
        }
        if let Some((_, old_bytes, _)) = self.entries.remove(&key) {
            self.bytes -= old_bytes;
        }
        while self.bytes + bytes > self.limit || self.entries.len() >= 256 {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, _, age))| *age)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some((_, old_bytes, _)) = self.entries.remove(&oldest) {
                self.bytes -= old_bytes;
            }
        }
        self.clock += 1;
        self.bytes += bytes;
        self.entries.insert(key, (value, bytes, self.clock));
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PacketKey {
    media: String,
    cells: Rect,
    geometry: Geometry,
}
struct Painter {
    rasters: BudgetCache<(String, CellSize), Raster>,
    packets: BudgetCache<PacketKey, [u8]>,
    kitty: kitty::Cache,
}
impl Default for Painter {
    fn default() -> Self {
        Self {
            rasters: BudgetCache::new(32 * 1024 * 1024),
            packets: BudgetCache::new(64 * 1024 * 1024),
            kitty: kitty::Cache::default(),
        }
    }
}
impl Painter {
    fn packet(&mut self, cache: &Path, p: &Placement, geometry: Geometry) -> Option<Arc<[u8]>> {
        let Source::Cells { left, top } = p.source else {
            return None;
        };
        let cells = Rect::new(left, top, p.area.width, p.area.height);
        let key = PacketKey {
            media: p.key.clone(),
            cells,
            geometry,
        };
        if let Some(packet) = self.packets.get(&key) {
            return Some(packet);
        }
        let cell = geometry.cell?;
        let raster_key = (p.key.clone(), cell);
        let raster = if let Some(raster) = self.rasters.get(&raster_key) {
            raster
        } else {
            let raster = Arc::new(Raster::load(cache, &p.key, cell)?);
            self.rasters
                .insert(raster_key, Arc::clone(&raster), raster.bytes());
            raster
        };
        let packet: Arc<[u8]> = raster
            .slice(cells.x, cells.y, cells.width, cells.height, geometry.tmux)?
            .into();
        self.packets.insert(key, Arc::clone(&packet), packet.len());
        Some(packet)
    }

    fn prepare(
        &mut self,
        cache: &Path,
        placements: &[Placement],
        geometry: Geometry,
        redraw: bool,
    ) -> PreparedPaint {
        if let Some(context) = geometry.kitty.filter(|_| geometry.cached()) {
            if !self.kitty.needs_refresh(context) && !redraw {
                return PreparedPaint::Native(Vec::new());
            }
            // Only moving text/graphics needs retirement. Replacing the same
            // Kitty placement is atomic and must not expose an empty image.
            let retired = if redraw && context.visible {
                self.kitty.retire(context, placements)
            } else {
                Vec::new()
            };
            let (placements, packet) = self.kitty.frame(cache, placements, context);
            return PreparedPaint::Cached {
                placements,
                retired,
                packet,
                visible: context.visible,
                redraw,
            };
        }
        PreparedPaint::Native(
            placements
                .iter()
                .filter_map(|p| {
                    self.packet(cache, p, geometry)
                        .map(|packet| (p.clone(), packet))
                })
                .collect(),
        )
    }
}

static PAINTER: OnceLock<Mutex<Painter>> = OnceLock::new();
pub(crate) enum PreparedPaint {
    Native(Vec<(Placement, Arc<[u8]>)>),
    Cached {
        placements: Vec<Placement>,
        retired: Vec<u8>,
        packet: Vec<u8>,
        visible: bool,
        redraw: bool,
    },
}
pub(crate) fn prepare_paint(
    placements: &[Placement],
    geometry: Option<Geometry>,
    redraw: bool,
) -> PreparedPaint {
    let Some(geometry) = geometry else {
        return PreparedPaint::Native(Vec::new());
    };
    if helper().is_none() {
        return PreparedPaint::Native(Vec::new());
    }
    let mut painter = PAINTER
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    painter.prepare(
        &inline_raster::cache_directory(),
        placements,
        geometry,
        redraw,
    )
}

pub(crate) fn rows_changed(before: &Buffer, after: &Buffer, media: &[Placement]) -> bool {
    if media.is_empty() {
        return false;
    }
    if before.area != after.area {
        return true;
    }
    media
        .iter()
        .any(|placement| placement.area.positions().any(|pos| before[pos] != after[pos]))
}
// Clear only old pixels outside the next successfully prepared image areas.
// New SIXEL is sent first, so tmux already owns the replacement when these
// exposed strips remove its old image entry and request a pane redraw.
pub(crate) fn dirty_exposed(buffer: &mut Buffer, previous: &[Placement], next: &[Placement]) {
    for p in previous {
        for position in p.area.intersection(buffer.area).positions() {
            if !next.iter().any(|p| p.area.contains(position)) {
                buffer[position].set_diff_option(CellDiffOption::AlwaysUpdate);
            }
        }
    }
}

impl PreparedPaint {
    fn updates_client(&self) -> bool {
        matches!(self, Self::Cached { retired, packet, .. }
            if !retired.is_empty() || !packet.is_empty())
    }

    pub(crate) fn placements(&self) -> Vec<Placement> {
        match self {
            Self::Cached { placements, .. } => placements.clone(),
            Self::Native(slices) => slices.iter().map(|(p, _)| p.clone()).collect(),
        }
    }
}

// Only writes already prepared bytes. Called after the terminal text diff.
pub(crate) fn paint_before(
    writer: &mut impl Write,
    prepared: &PreparedPaint,
) -> std::io::Result<()> {
    if let PreparedPaint::Cached {
        retired,
        visible,
        redraw,
        ..
    } = prepared
    {
        if *visible && *redraw && prepared.updates_client() {
            kitty::sync(writer, true)?;
        }
        writer.write_all(retired)?;
    }
    Ok(())
}

pub(crate) fn paint_prepared(
    writer: &mut impl Write,
    prepared: &PreparedPaint,
) -> std::io::Result<()> {
    match prepared {
        PreparedPaint::Cached {
            packet,
            visible,
            redraw,
            ..
        } => {
            // Hidden panes may delete their own IDs, but must never alter the
            // visible pane's global Sync state or its cursor/scroll region.
            if !visible {
                writer.write_all(packet)?;
                return Ok(());
            }
            if !prepared.updates_client() {
                return Ok(());
            }
            // Moving text must reach tmux before the new placement. An unchanged
            // image refresh needs only one atomic placement, with no global Sync
            // or scroll-region changes that could interfere with another pane.
            if *redraw {
                writer.write_all(b"\x1b7\x1b[r\x1b8")?;
            }
            writer.write_all(packet)?;
            if *redraw {
                kitty::sync(writer, false)?;
            }
        }
        PreparedPaint::Native(slices) => {
            for (p, packet) in slices {
                // An ordinary cell write retires overlapping tmux SIXEL
                // layers. Without it, each page stays in tmux's image list
                // and pane focus redraws replay every previously viewed page.
                write!(
                    writer,
                    "\x1b7\x1b[{};{}H \x1b[{};{}H",
                    p.area.y + 1,
                    p.area.x + 1,
                    p.area.y + 1,
                    p.area.x + 1
                )?;
                writer.write_all(packet)?;
                writer.write_all(b"\x1b8")?;
            }
        }
    }
    Ok(())
}

pub(crate) fn cleanup(writer: &mut impl Write) {
    if let Some(painter) = PAINTER.get() {
        let _ = painter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kitty
            .cleanup(writer);
    }
}
