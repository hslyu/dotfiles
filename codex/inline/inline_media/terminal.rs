//! Observe tmux off the render thread and track focus and graphics capability.
use super::kitty;
use crate::inline_raster::{self, CellSize};
use itertools::Itertools;
use std::env;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

static OBSERVER: OnceLock<GeometryObserver> = OnceLock::new();

pub(crate) fn set_focused(focused: bool) {
    // Both app switches and tmux window changes send FocusLost. Wait for
    // fresh pane coordinates before retiring or replaying any placements.
    kitty::set_focused(focused);
    if let Some(observer) = OBSERVER.get() {
        let mut state = observer.state.lock().unwrap_or_else(|e| e.into_inner());
        state.requested = state.requested.wrapping_add(1);
        drop(state);
        let _ = observer.refresh.try_send(());
    }
}

pub(crate) fn defer_focus_frame() -> bool {
    ACTIVE.load(Ordering::Relaxed)
        && OBSERVER.get().is_some_and(|observer| {
            let state = observer.state.lock().unwrap_or_else(|e| e.into_inner());
            state.geometry.cached() && state.requested != state.ready
        })
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) fn set_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
    if enabled() && geometry().cached() {
        configure_kitty_pane();
    }
}

// tmux's "on" drops passthrough from hidden panes, including the delete
// sent just after a window switch. Scope "all" to this graphics pane.
fn configure_kitty_pane() {
    let Ok(pane) = env::var("TMUX_PANE") else {
        return;
    };
    // One round trip with the usual buffer size. Never lower a larger limit.
    const MIN_BUFFER: usize = 32 * 1024 * 1024;
    let ready = tmux_output(&[
        "set-option",
        "-p",
        "-t",
        &pane,
        "allow-passthrough",
        "all",
        ";",
        "show-options",
        "-sv",
        "input-buffer-size",
    ])
    .is_some_and(|limit| {
        limit.trim().parse::<usize>().is_ok_and(|size| size >= MIN_BUFFER)
            || tmux_output(&["set-option", "-s", "input-buffer-size", &MIN_BUFFER.to_string()])
                .is_some()
    });
    if !ready {
        kitty::invalidate_changed_client(None);
    }
}

pub(super) fn enabled() -> bool {
    static MEDIA: LazyLock<bool> =
        LazyLock::new(|| env::var("CODEX_INLINE_MEDIA").as_deref() == Ok("1"));
    ACTIVE.load(Ordering::Relaxed) && *MEDIA
}

pub(crate) fn pdf_geometry() -> Option<(CellSize, bool)> {
    enabled().then_some(())?;
    let geometry = geometry();
    Some((geometry.cell?, geometry.cached()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Geometry {
    pub(super) cell: Option<CellSize>,
    pub(super) tmux: bool,
    pub(super) awaiting_identity: bool,
    pub(super) kitty: Option<kitty::Context>,
}

struct GeometryObserver {
    state: Arc<Mutex<GeometrySnapshot>>,
    refresh: mpsc::SyncSender<()>,
}

struct GeometrySnapshot {
    geometry: Geometry,
    client_focused: bool,
    requested: u64,
    ready: u64,
}

impl GeometryObserver {
    fn new() -> Self {
        let fallback = Geometry {
            cell: environment_cell(),
            awaiting_identity: false,
            tmux: true,
            kitty: None,
        };
        let (initial, client_focused) = tmux_geometry().unwrap_or((fallback, false));
        let state = Arc::new(Mutex::new(GeometrySnapshot {
            geometry: initial,
            client_focused,
            requested: 0,
            ready: 0,
        }));
        let background = Arc::clone(&state);
        let (refresh, requests) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new().name("inline-cell-size".into()).spawn(move || {
            let mut waiting_since = None;
            loop {
                // Focus events coalesce and refresh immediately. The timeout
                // recovers from native tmux redraws and missed focus events.
                let _ = requests.recv_timeout(Duration::from_millis(500));
                while requests.try_recv().is_ok() {}
                let request = background.lock().unwrap_or_else(|e| e.into_inner()).requested;
                let (mut next, client_focused) =
                    tmux_geometry().unwrap_or((Geometry { cell: None, ..fallback }, false));
                // tmux can report SIXEL before its terminal identity reply.
                // Keep layout and text live, but avoid installing a transient
                // native image layer. Unknown terminals still get a fallback.
                if next.awaiting_identity {
                    let start = waiting_since.get_or_insert_with(Instant::now);
                    next.awaiting_identity = start.elapsed() < Duration::from_secs(1);
                } else {
                    waiting_since = None;
                }
                let mut state = background.lock().unwrap_or_else(|e| e.into_inner());
                if request != state.requested {
                    continue;
                }
                kitty::invalidate_changed_client(next.kitty);
                let changed = state.geometry != next;
                let focus_event = state.ready != request;
                state.geometry = next;
                state.client_focused = client_focused;
                state.ready = request;
                drop(state);
                if ACTIVE.load(Ordering::Relaxed) {
                    let foreground = client_focused && next.kitty.is_some_and(|c| c.visible);
                    if foreground {
                        kitty::schedule_recheck(next.kitty);
                    }
                    kitty::tick(changed, focus_event, foreground);
                }
            }
        });
        Self { state, refresh }
    }

    fn snapshot(&self) -> (Geometry, bool) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.geometry, state.client_focused)
    }
}

impl Geometry {
    pub(crate) fn cached(self) -> bool {
        self.kitty.is_some_and(kitty::Context::confirmed)
    }
}

pub(crate) fn probe_query() -> Vec<u8> {
    let Some((geometry, true)) = tmux_snapshot() else {
        return Vec::new();
    };
    kitty::probe_query(geometry.kitty)
}
pub(crate) fn observe_probe(bytes: &[u8]) -> bool {
    let confirmed = kitty::observe_probe(bytes, geometry().kitty);
    // A TUI started in a background window can first confirm Kitty long
    // after set_active, as can a session reattached to a new client.
    if confirmed && enabled() {
        configure_kitty_pane();
    }
    confirmed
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
    let read = |key| env::var(key).ok()?.parse().ok();
    let cell = [read("CODEX_INLINE_CELL_WIDTH")?, read("CODEX_INLINE_CELL_HEIGHT")?];
    inline_raster::valid_cell(cell).then_some(cell)
}

fn tmux_output(args: &[&str]) -> Option<String> {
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
    let output = child.wait_with_output().ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout).ok()
}

fn tmux_geometry() -> Option<(Geometry, bool)> {
    let pane = env::var("TMUX_PANE").ok()?;
    if !pane.starts_with('%') || pane.len() < 2 || !pane[1..].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    const PANE: &str = concat!(
        "#{client_cell_width}|#{client_cell_height}|#{sixel_support}|#{client_termfeatures}|",
        "#{client_termtype}|#{session_attached}|#{window_linked}|#{window_active}|#{pane_in_mode}|",
        "#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|",
        "#{window_width}|#{window_height}|#{status}|#{status-position}|#{pane_active}|#{allow-passthrough}",
    );
    const CLIENT: &str = concat!(
        "#{client_termtype}|#{client_width}|#{client_height}|#{client_tty}|#{client_pid}|",
        "#{client_flags}|#{client_cell_width}|#{client_cell_height}",
    );
    let text = tmux_output(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        PANE,
        ";",
        "list-clients",
        "-t",
        &pane,
        "-F",
        CLIENT,
    ])?;
    parse_geometry(&text)
}

fn parse_geometry(text: &str) -> Option<(Geometry, bool)> {
    let mut lines = text.lines();
    let [width, height, support, features, term, pane @ ..] =
        lines.next()?.split('|').collect_array::<19>()?;
    let native = support == "1" && features.split(',').any(|f| f == "sixel");
    let (kitty, client_focused, cell) = match kitty::Context::parse(&pane, lines) {
        Some((context, focused, size)) => (Some(context), focused, Some(size)),
        None => {
            let size = [width.parse().ok()?, height.parse().ok()?];
            (None, false, (native && inline_raster::valid_cell(size)).then_some(size))
        }
    };
    let geometry = Geometry {
        cell,
        tmux: true,
        awaiting_identity: term.is_empty() && pane[0] == "1",
        kitty,
    };
    Some((geometry, client_focused))
}

fn tmux_snapshot() -> Option<(Geometry, bool)> {
    static IN_TMUX: LazyLock<bool> =
        LazyLock::new(|| env::var_os("TMUX").is_some_and(|s| !s.is_empty()));
    IN_TMUX.then(|| OBSERVER.get_or_init(GeometryObserver::new).snapshot())
}

pub(crate) fn geometry() -> Geometry {
    if let Some((geometry, _)) = tmux_snapshot() {
        // Query tmux in the observer: its pane ioctl can keep stale pixels
        // after reattach. Drawing reads only the latest in-memory snapshot.
        return geometry;
    }
    let cell = crossterm::terminal::window_size()
        .ok()
        .and_then(cell_from_window)
        .or_else(environment_cell)
        .or(Some([8, 16]));
    Geometry { cell, tmux: false, awaiting_identity: false, kitty: None }
}
