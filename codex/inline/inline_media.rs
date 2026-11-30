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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Placement {
    key: String,
    x: u16,
    y: u16,
    top: u16,
    rows: u16,
    cols: u16,
}
impl Placement {
    pub(crate) fn area(&self) -> Rect {
        Rect::new(self.x, self.y, self.cols, self.rows)
    }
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
    if kind == "image" {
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
            if kind == "image" {
                return (if geometry.cached() {
                    inline_raster::prepare_cached_image
                } else {
                    inline_raster::prepare_image
                })(source, cwd.unwrap_or(Path::new(".")), cols as u16, cell);
            }
            if kind != "math" {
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
            output
                .status
                .success()
                .then(|| serde_json::from_slice::<Media>(&output.stdout).ok())
                .flatten()
        })
        .as_ref()?;
    Some(
        (0..media.rows)
            .map(|row| format!("\u{e000}{}:{row:02}:{}\u{e001}", media.key, media.cols))
            .collect::<Vec<_>>()
            .join("\n"),
    )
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
    for y in area.top()..area.bottom() {
        let text: String = (area.left()..area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        let Some(start) = text.find('\u{e000}') else {
            continue;
        };
        let Some(end) = text[start..].find('\u{e001}').map(|end| start + end) else {
            continue;
        };
        let parts: Vec<_> = text[start + '\u{e000}'.len_utf8()..end]
            .split(':')
            .collect();
        if parts.len() != 3
            || parts[0].len() != 16
            || !parts[0].bytes().all(|c| c.is_ascii_hexdigit())
        {
            continue;
        }
        let (Ok(top), Ok(cols)) = (parts[1].parse::<u16>(), parts[2].parse::<u16>()) else {
            continue;
        };
        if top >= 30 || cols == 0 || cols > 240 {
            continue;
        }
        let x = area.left() + unicode_width::UnicodeWidthStr::width(&text[..start]) as u16;
        if x >= area.right() {
            continue;
        }
        let marker_cols =
            unicode_width::UnicodeWidthStr::width(&text[start..end + '\u{e001}'.len_utf8()]) as u16;
        for col in x..(x + marker_cols).max(x + cols).min(area.right()) {
            // SIXEL is opaque. Text-selection attributes on its placeholder
            // cells have no visible meaning and must not erase its pixels.
            buffer[(col, y)].reset();
        }
        if let Some(previous) = result.last_mut()
            && previous.key == parts[0]
            && previous.x == x
            && previous.y + previous.rows == y
            && previous.top + previous.rows == top
            && previous.cols == cols.min(area.right() - x)
        {
            previous.rows += 1;
        } else {
            result.push(Placement {
                key: parts[0].to_string(),
                x,
                y,
                top,
                rows: 1,
                cols: cols.min(area.right() - x),
            });
        }
    }
    result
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
                    let request = background.lock().unwrap_or_else(|e| e.into_inner()).requested;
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
        self.state.lock().unwrap_or_else(|e| e.into_inner()).geometry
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
        "#{client_cell_width}|#{client_cell_height}|#{sixel_support}|#{client_termfeatures}|#{client_termname}|#{session_attached}|#{window_linked}|#{window_active}|#{pane_in_mode}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_width}|#{window_height}|#{client_width}|#{client_height}|#{status}|#{status-position}|#{client_tty}|#{client_pid}|#{pane_active}|#{client_flags}|#{allow-passthrough}",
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
    top: u16,
    rows: u16,
    cols: u16,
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
        let key = PacketKey {
            media: p.key.clone(),
            top: p.top,
            rows: p.rows,
            cols: p.cols,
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
        let packet: Arc<[u8]> = raster.slice(p.top, p.rows, p.cols, geometry.tmux)?.into();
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
            // Only moving text/graphics needs retirement. Replacing the same
            // Kitty placement is atomic and must not expose an empty image.
            let retired = if redraw && context.visible {
                self.kitty.retire(context)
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
                .filter_map(|p| self.packet(cache, p, geometry).map(|packet| (p.clone(), packet)))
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
    painter.prepare(&inline_raster::cache_directory(), placements, geometry, redraw)
}

pub(crate) fn rows_changed(before: &Buffer, after: &Buffer, media: &[Placement]) -> bool {
    if media.is_empty() {
        return false;
    }
    if before.area != after.area {
        return true;
    }
    media.iter().any(|p| {
        (p.y..p.y + p.rows).any(|y| (p.x..p.x + p.cols).any(|x| before[(x, y)] != after[(x, y)]))
    })
}
#[cfg(test)]
pub(crate) fn dirty(buffer: &mut Buffer, placements: &[Placement]) {
    dirty_exposed(buffer, placements, &[]);
}

// Clear only old pixels outside the next successfully prepared image areas.
// New SIXEL is sent first, so tmux already owns the replacement when these
// exposed strips remove its old image entry and request a pane redraw.
pub(crate) fn dirty_exposed(buffer: &mut Buffer, previous: &[Placement], next: &[Placement]) {
    for p in previous {
        let area = p.area().intersection(buffer.area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if !next.iter().any(|p| p.area().contains((x, y).into())) {
                    buffer[(x, y)].set_diff_option(CellDiffOption::AlwaysUpdate);
                }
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
    if let PreparedPaint::Cached { retired, visible, redraw, .. } = prepared {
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
        PreparedPaint::Cached { packet, visible, redraw, .. } => {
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
                write!(writer, "\x1b7\x1b[{};{}H", p.y + 1, p.x + 1)?;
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

#[cfg(test)]
fn paint(writer: &mut impl Write, placements: &[Placement]) -> std::io::Result<()> {
    paint_prepared(writer, &prepare_paint(placements, Some(geometry()), true))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_refresh_never_deletes_pixels_but_scroll_still_retires_before_text() {
        let directory = tempfile::tempdir().unwrap();
        let p = fixture(directory.path());
        let context = kitty::Context {
            client: 99, x: 0, y: 0, width: 80, height: 40, visible: true,
        };
        let reply = format!("\x1b_Gi={};OK\x1b\\", 0xCD180001u32);
        assert!(kitty::observe_probe(reply.as_bytes(), Some(context)));
        let geometry = Geometry { cell: Some([20, 44]), tmux: true, kitty: Some(context) };
        let mut painter = Painter::default();
        let encode = |prepared: &PreparedPaint| {
            let mut output = Vec::new();
            paint_before(&mut output, prepared).unwrap();
            output.extend_from_slice(b"TEXT");
            paint_prepared(&mut output, prepared).unwrap();
            String::from_utf8(output).unwrap()
        };
        let initial = encode(&painter.prepare(directory.path(), &[p.clone()], geometry, true));
        assert!(initial.contains("a=t,"));
        std::fs::remove_dir_all(directory.path().join(&p.key)).unwrap();
        for _ in 0..32 {
            let output = encode(&painter.prepare(directory.path(), &[p.clone()], geometry, false));
            assert!(output.contains("a=p,"));
            for forbidden in ["a=d,", "a=t,", "2026", "\x1b[r"] {
                assert!(!output.contains(forbidden), "unchanged refresh emitted {forbidden:?}");
            }
            assert!(output.len() < 150);
        }
        let scrolled = Placement { top: 1, rows: 1, y: 1, ..p };
        let output = encode(&painter.prepare(directory.path(), &[scrolled], geometry, true));
        assert!(output.find("2026h").unwrap() < output.find("a=d,").unwrap());
        assert!(output.find("a=d,").unwrap() < output.find("TEXT").unwrap());
        assert!(output.find("TEXT").unwrap() < output.find("a=p,").unwrap());
        assert!(output.find("a=p,").unwrap() < output.find("2026l").unwrap());
        assert!(!output.contains("a=t,"));
        kitty::invalidate_changed_client(None);
    }

    #[test]
    fn hidden_frames_delete_once_then_leave_the_clients_sync_state_alone() {
        let directory = tempfile::tempdir().unwrap();
        let placement = fixture(directory.path());
        let visible = kitty::Context {
            client: 99, x: 0, y: 0, width: 80, height: 40, visible: true,
        };
        let hidden = kitty::Context { visible: false, ..visible };
        let mut cache = kitty::Cache::default();
        cache.frame(directory.path(), &[placement.clone()], visible);
        for frame in 0..3 {
            let retired = cache.retire(hidden);
            let (placements, packet) = cache.frame(directory.path(), &[placement.clone()], hidden);
            let prepared = PreparedPaint::Cached { placements, retired, packet, visible: false, redraw: true };
            let mut output = Vec::new();
            paint_before(&mut output, &prepared).unwrap();
            paint_prepared(&mut output, &prepared).unwrap();
            if frame == 0 {
                assert!(String::from_utf8_lossy(&output).contains("a=d,d=i,"));
                assert!(!String::from_utf8_lossy(&output).contains("2026"));
            } else {
                assert!(output.is_empty(), "hidden redraw changed the physical terminal's Sync state");
            }
        }
    }

    fn fixture(cache: &Path) -> Placement {
        let key = "0123456789abcdef";
        let directory = cache.join(key);
        std::fs::create_dir_all(&directory).unwrap();
        let meta = Media {
            key: key.into(),
            cols: 4,
            rows: 6,
            cell: [20, 44],
        };
        std::fs::write(
            directory.join("media.json"),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
        image::RgbImage::from_pixel(80, 264, image::Rgb([255, 0, 0]))
            .save(directory.join("image.png"))
            .unwrap();
        Placement {
            key: key.into(),
            x: 0,
            y: 0,
            top: 0,
            rows: 2,
            cols: 4,
        }
    }

    #[test]
    fn warm_scroll_slices_use_memory_and_geometry_changes_get_distinct_packets() {
        let directory = tempfile::tempdir().unwrap();
        let p = fixture(directory.path());
        let mut painter = Painter::default();
        let old = Geometry {
            cell: Some([20, 44]),
            tmux: true,
            kitty: None,
        };
        let new = Geometry {
            cell: Some([10, 22]),
            tmux: true,
            kitty: None,
        };
        let packet = painter.packet(directory.path(), &p, old).unwrap();
        let resized = painter.packet(directory.path(), &p, new).unwrap();
        assert!(String::from_utf8_lossy(&packet).contains("\"1;1;80;84"));
        assert!(String::from_utf8_lossy(&resized).contains("\"1;1;40;42"));
        std::fs::remove_dir_all(directory.path().join(&p.key)).unwrap();
        // Both identical redraws and previously unseen scroll crops work after
        // deleting all backing files. Neither starts a process or reloads PNG.
        assert!(Arc::ptr_eq(
            &packet,
            &painter.packet(directory.path(), &p, old).unwrap()
        ));
        let scrolled = Placement {
            top: 2,
            ..p.clone()
        };
        assert!(painter.packet(directory.path(), &scrolled, old).is_some());
        let clipped = Placement { cols: 2, ..p };
        let packet = painter.packet(directory.path(), &clipped, old).unwrap();
        assert!(String::from_utf8_lossy(&packet).contains("\"1;1;40;84"));
    }

    #[test]
    fn packet_cache_evicts_least_recently_used_entries_within_its_byte_budget() {
        let mut cache = BudgetCache::<u8, [u8]>::new(6);
        cache.insert(1, Arc::from(&b"abc"[..]), 3);
        cache.insert(2, Arc::from(&b"def"[..]), 3);
        assert!(cache.get(&1).is_some());
        cache.insert(3, Arc::from(&b"ghi"[..]), 3);
        assert!(cache.get(&2).is_none());
        assert!(cache.get(&1).is_some());
        assert!(cache.get(&3).is_some());
        assert_eq!(cache.bytes, 6);
        cache.insert(4, Arc::from(&b"too large"[..]), 9);
        assert!(cache.get(&4).is_none());
        assert_eq!(cache.bytes, 6);
    }

    #[test]
    fn pixel_only_font_changes_are_detected_without_subprocess_queries() {
        let size = |width, height| crossterm::terminal::WindowSize {
            columns: 190,
            rows: 40,
            width,
            height,
        };
        assert_eq!(cell_from_window(size(3800, 1760)), Some([20, 44]));
        assert_eq!(cell_from_window(size(1900, 880)), Some([10, 22]));
        assert_eq!(cell_from_window(size(0, 0)), None);
        assert_eq!(cell_from_window(size(3801, 1760)), None);
    }

    #[test]
    #[ignore = "Opt-in benchmark against the cached screenshot figure"]
    fn benchmark_rust_redraw_cache() {
        use std::hint::black_box;
        use std::time::Instant;
        let key =
            std::env::var("CODEX_INLINE_BENCH_KEY").unwrap_or_else(|_| "45637de577bd8aa6".into());
        let cache = inline_raster::cache_directory();
        let mut painter = Painter::default();
        let p = Placement {
            key,
            x: 2,
            y: 1,
            top: 0,
            rows: 18,
            cols: 90,
        };
        let geometry = Geometry {
            cell: Some([20, 44]),
            tmux: true,
            kitty: None,
        };
        let start = Instant::now();
        let packet = painter
            .packet(&cache, &p, geometry)
            .expect("benchmark figure cache");
        let cold_ms = start.elapsed().as_secs_f64() * 1000.0;
        let iterations = 20000;
        let start = Instant::now();
        for _ in 0..iterations {
            black_box(painter.packet(&cache, black_box(&p), geometry).unwrap());
        }
        let warm_us = start.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(iterations);
        let start = Instant::now();
        for top in 0..18 {
            let slice = Placement {
                top,
                rows: 6.min(18 - top),
                ..p.clone()
            };
            black_box(painter.packet(&cache, &slice, geometry).unwrap());
        }
        let slices_ms = start.elapsed().as_secs_f64() * 1000.0 / 18.0;
        println!(
            "INLINE_RUST_BENCH cold_ms={cold_ms:.3} warm_us={warm_us:.3} new_slice_ms={slices_ms:.3} bytes={}",
            packet.len()
        );
    }

    #[test]
    fn dragging_selection_across_and_beside_an_image_never_erases_its_pixels() {
        use ratatui::style::{Color, Modifier, Style};
        let mut before = Buffer::empty(Rect::new(0, 0, 80, 10));
        for y in 2..5 {
            before.set_string(
                3,
                y,
                format!("\u{e000}0123456789abcdef:{:02}:40\u{e001}", y - 2),
                Style::default(),
            );
        }
        let marked = before.clone();
        let media = scan(&mut before);
        for end in [1, 10, 42, 60, 79] {
            let mut selected = marked.clone();
            selected.set_style(
                Rect::new(0, 1, end, 6),
                Style::default()
                    .bg(Color::Blue)
                    .add_modifier(Modifier::REVERSED),
            );
            let selected_media = scan(&mut selected);
            assert_eq!(media, selected_media);
            assert!(
                !rows_changed(&before, &selected, &media),
                "selection end={end}"
            );
            assert!(!crate::custom_terminal::inline_media_updates_touch(
                &before, &selected, &media
            ));
            assert!(!crate::custom_terminal::inline_media_updates_touch(
                &selected, &before, &media
            ));
        }
    }

    #[test]
    fn clips_scrolled_media_groups_visible_rows_and_erases_markers() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 80, 8));
        for row in 0..3u16 {
            buffer.set_string(
                2,
                row + 1,
                format!("\u{e000}0123456789abcdef:{:02}:40\u{e001}", row + 4),
                ratatui::style::Style::default(),
            );
        }
        buffer.set_string(0, 6, "ordinary text", ratatui::style::Style::default());
        let placements = scan(&mut buffer);
        assert_eq!(
            placements,
            vec![Placement {
                key: "0123456789abcdef".into(),
                x: 2,
                y: 1,
                top: 4,
                rows: 3,
                cols: 40
            }]
        );
        assert_eq!(buffer[(2, 1)].symbol(), " ");
        assert_eq!(buffer[(0, 6)].symbol(), "o");
        dirty(&mut buffer, &placements);
        assert_eq!(buffer[(41, 3)].symbol(), " ");
        assert_eq!(buffer[(41, 3)].diff_option, CellDiffOption::AlwaysUpdate);
        assert_eq!(buffer[(42, 3)].symbol(), " ");
        assert_eq!(buffer[(42, 3)].diff_option, CellDiffOption::None);
    }
    #[test]
    fn incomplete_marker_does_not_reserve_or_paint_a_region() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 2));
        buffer.set_string(
            0,
            0,
            "\u{e000}0123456789abcdef",
            ratatui::style::Style::default(),
        );
        assert!(scan(&mut buffer).is_empty());
    }
    #[test]
    fn dirty_media_forces_blank_cells_through_the_terminal_diff() {
        let area = Rect::new(3, 2, 20, 6);
        let mut before = Buffer::empty(area);
        let after = before.clone();
        let media = vec![Placement {
            key: "0123456789abcdef".into(),
            x: 5,
            y: 3,
            top: 0,
            rows: 3,
            cols: 8,
        }];
        dirty(&mut before, &media);

        // Sixel pixels are absent from the text buffer, so even unchanged blanks
        // must be emitted to erase them. Exercise the same diff used by the TUI.
        let updates = before.diff_iter(&after).collect::<Vec<_>>();
        assert_eq!(updates.len(), 24);
        for (x, y, cell) in updates {
            assert!((5..13).contains(&x) && (3..6).contains(&y));
            assert_eq!(cell.symbol(), " ");
        }
        assert!(
            before
                .content
                .iter()
                .all(|cell| !cell.symbol().chars().any(char::is_control))
        );
    }
    #[test]
    fn typing_below_a_picture_does_not_repaint_its_payload() {
        let before = Buffer::empty(Rect::new(0, 0, 80, 20));
        let mut after = before.clone();
        let media = vec![Placement {
            key: "0123456789abcdef".into(),
            x: 2,
            y: 1,
            top: 0,
            rows: 3,
            cols: 40,
        }];
        after.set_string(0, 10, "typed prompt", ratatui::style::Style::default());
        assert!(!rows_changed(&before, &after, &media));
        after.set_string(0, 2, "changed image row", ratatui::style::Style::default());
        assert!(rows_changed(&before, &after, &media));
    }
    #[test]
    fn actual_markdown_math_and_image_reach_the_terminal_painter() {
        if std::env::var_os("CODEX_INLINE_RENDERER").is_none() {
            return;
        }
        use ratatui::widgets::Widget;
        set_active(true);
        let image = std::env::var("CODEX_INLINE_TEST_IMAGE").expect("test image fixture");
        let source = format!(
            "before\n\n$$\\frac{{1}}{{D}}\\sum_{{d=1}}^D x_d$$\n\nafter\n\n![fixture]({image})\n\nend"
        );
        let text = crate::markdown_render::render_markdown_text_with_width(&source, Some(100));
        assert!(
            text.lines
                .iter()
                .any(|line| line.to_string().contains('\u{e000}')),
            "math/image replacement was not emitted"
        );
        let mut buffer = Buffer::empty(Rect::new(0, 0, 100, 60));
        ratatui::widgets::Paragraph::new(text.clone()).render(buffer.area, &mut buffer);
        let media = prepare(&mut buffer);
        assert_eq!(
            media.len(),
            2,
            "equation and image must occupy separate regions"
        );
        assert!(media[1].y >= media[0].y + media[0].rows);
        let mut output = Vec::new();
        paint(&mut output, &media).unwrap();
        assert!(
            output.windows(3).any(|part| part == b"\x1bP0"),
            "missing native Sixel payload"
        );
        assert!(output.windows(2).any(|part| part == b"\x1b7"));
        assert!(
            !buffer
                .content
                .iter()
                .any(|cell| cell.symbol().contains('\u{e000}'))
        );

        // Include the real terminal draw: prepare -> invalidate -> diff -> paint.
        // Calling prepare and paint alone misses invalid symbols in the old buffer.
        let mut terminal = crate::custom_terminal::Terminal::with_options(
            crate::test_backend::VT100Backend::new(100, 60),
        )
        .unwrap();
        terminal.set_viewport_area(buffer.area);
        for offset in [0, 0, 2] {
            terminal
                .draw(|frame| {
                    let mut area = frame.area();
                    area.y += offset;
                    area.height -= offset;
                    ratatui::widgets::Paragraph::new(text.clone()).render(area, frame.buffer_mut());
                })
                .unwrap();
            assert!(terminal.previous_buffer().content.iter().all(|cell| {
                !cell.symbol().chars().any(char::is_control) && !cell.symbol().contains('\u{e000}')
            }));
        }
        // Emulate stale pixels outside Ratatui's knowledge, then remove the media.
        write!(
            terminal.backend_mut(),
            "\x1b[{};{}Hstale media",
            media[0].y + 3,
            media[0].x + 1,
        )
        .unwrap();
        terminal.draw(|_| {}).unwrap();
        assert_eq!(terminal.backend().vt100().screen().contents().trim(), "");
        set_active(false);
    }
}
