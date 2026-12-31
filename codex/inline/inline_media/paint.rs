//! Prepare image packets before emitting a single ordered text and graphics frame.
use super::{BudgetCache, Geometry, Placement, PlacementKind, Source, enabled, kitty};
use crate::inline_raster::{self, CellSize, Raster};
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, PartialEq, Eq, Hash)]
struct PacketKey {
    media: String,
    cells: Rect,
    geometry: Geometry,
}
struct Painter {
    cache: PathBuf,
    rasters: BudgetCache<(String, CellSize), Raster>,
    packets: BudgetCache<PacketKey, [u8]>,
    kitty: kitty::Cache,
}
impl Default for Painter {
    fn default() -> Self {
        Self {
            cache: inline_raster::cache_directory(),
            rasters: BudgetCache::new(32 * 1024 * 1024),
            packets: BudgetCache::new(64 * 1024 * 1024),
            kitty: kitty::Cache::default(),
        }
    }
}
impl Painter {
    fn packet(&mut self, p: &Placement, geometry: Geometry) -> Option<Arc<[u8]>> {
        let Source::Cells { left, top } = p.source else {
            return None;
        };
        if let PlacementKind::Draft(bytes) = &p.kind {
            return Some(Arc::clone(bytes));
        }
        let cells = Rect::new(left, top, p.area.width, p.area.height);
        let key = PacketKey { media: p.key.clone(), cells, geometry };
        self.packets.get_or_load(&key, || {
            let cell = geometry.cell?;
            let raster = self.rasters.get_or_load(&(p.key.clone(), cell), || {
                let raster = Arc::new(Raster::load(&self.cache, &p.key, cell)?);
                let size = raster.bytes();
                Some((raster, size))
            })?;
            let packet = raster.slice(left, top, cells.width, cells.height, geometry.tmux)?;
            let size = packet.len();
            Some((packet.into(), size))
        })
    }

    fn prepare(
        &mut self,
        placements: &mut Vec<Placement>,
        geometry: Geometry,
        redraw: bool,
        retained: impl Fn(&Placement) -> bool,
    ) -> PreparedPaint {
        if let Some(context) = geometry.kitty.filter(|_| geometry.cached()) {
            if !self.kitty.needs_refresh(context) && !redraw {
                return PreparedPaint::Native { slices: Vec::new(), stale: Vec::new() };
            }
            let (retired, packet) = self.kitty.frame(&self.cache, placements, context);
            return PreparedPaint::Cached { retired, packet, visible: context.visible, redraw };
        }
        if !redraw {
            return PreparedPaint::Native { slices: Vec::new(), stale: Vec::new() };
        }
        let mut slices = Vec::with_capacity(placements.len());
        placements.retain(|p| {
            // Replacing a SIXEL starts by erasing the old layer. Keep a
            // stationary pane intact while another pane scrolls.
            if retained(p) {
                return true;
            }
            let Some(packet) = self.packet(p, geometry) else {
                return false;
            };
            slices.push((p.area, packet));
            true
        });
        let mut stale = Vec::new();
        self.kitty.discard(&mut stale);
        PreparedPaint::Native { slices, stale }
    }
}

static PAINTER: OnceLock<Mutex<Painter>> = OnceLock::new();
pub(crate) enum PreparedPaint {
    Native { slices: Vec<(Rect, Arc<[u8]>)>, stale: Vec<u8> },
    Cached { retired: Vec<u8>, packet: Vec<u8>, visible: bool, redraw: bool },
}
pub(crate) fn prepare_paint(
    placements: &mut Vec<Placement>,
    geometry: Option<Geometry>,
    redraw: bool,
    retained: impl Fn(&Placement) -> bool,
) -> PreparedPaint {
    // Keep the original vector and remove only placements that failed to paint.
    let Some(geometry) = geometry.filter(|g| !g.awaiting_identity && enabled()) else {
        if redraw {
            placements.clear();
        }
        return PreparedPaint::Native { slices: Vec::new(), stale: Vec::new() };
    };
    PAINTER
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prepare(placements, geometry, redraw, retained)
}

pub(crate) fn rows_changed(before: &Buffer, after: &Buffer, media: &[Placement]) -> bool {
    if media.is_empty() {
        return false;
    }
    if before.area != after.area {
        return true;
    }
    // Compare contiguous row slices. A large stationary image used to do
    // two coordinate lookups per cell on every spinner frame.
    media.iter().any(|placement| {
        let area = placement.area;
        if area.is_empty() {
            return false;
        }
        if area.intersection(before.area) != area {
            return true;
        }
        let width = usize::from(area.width);
        (area.top()..area.bottom()).any(|y| {
            let start = before.index_of(area.x, y);
            before.content[start..start + width] != after.content[start..start + width]
        })
    })
}

// Clear only old pixels outside the next successfully prepared image areas.
// New SIXEL is sent first, so tmux already owns the replacement when these
// exposed strips remove its old image entry and request a pane redraw.
pub(crate) fn dirty_exposed(buffer: &mut Buffer, previous: &[Placement], next: &[Placement]) {
    for p in previous {
        if next.iter().any(|new| new.area.intersection(p.area) == p.area) {
            continue;
        }
        let area = p.area.intersection(buffer.area);
        for y in area.top()..area.bottom() {
            let mut x = area.left();
            while x < area.right() {
                if let Some(cover) = next.iter().find(|p| p.area.contains((x, y).into())) {
                    x = cover.area.right();
                } else {
                    buffer[(x, y)].set_diff_option(CellDiffOption::AlwaysUpdate);
                    x += 1;
                }
            }
        }
    }
}

impl PreparedPaint {
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Native { slices, stale } => slices.is_empty() && stale.is_empty(),
            Self::Cached { retired, packet, .. } => retired.is_empty() && packet.is_empty(),
        }
    }

    pub(crate) fn redraws_kitty(&self) -> bool {
        matches!(self, Self::Cached { redraw: true, .. })
    }

    // tmux owns SIXEL layers. Install them before clearing exposed text.
    // Kitty placements live on the client and must follow the text diff.
    pub(crate) fn write_frame(
        &self,
        writer: &mut impl Write,
        draw_text: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut output = Vec::new();
        match self {
            Self::Native { slices, stale } => {
                for (area, packet) in slices {
                    // An ordinary cell write retires the previous tmux SIXEL layer.
                    let (row, col) = (area.y + 1, area.x + 1);
                    write!(output, "\x1b7\x1b[{row};{col}H \x1b[{row};{col}H")?;
                    output.extend_from_slice(packet);
                    output.extend_from_slice(b"\x1b8");
                }
                draw_text(&mut output)?;
                output.extend_from_slice(stale);
            }
            Self::Cached { retired, packet, visible, redraw } => {
                // Hidden panes may delete their IDs, but must not change
                // the foreground pane's sync state or scroll region.
                let sync = *visible && *redraw;
                if sync {
                    kitty::sync(&mut output, true)?;
                }
                output.extend_from_slice(retired);
                draw_text(&mut output)?;
                if sync {
                    output.extend_from_slice(b"\x1b7\x1b[r\x1b8");
                }
                output.extend_from_slice(packet);
                if sync {
                    kitty::sync(&mut output, false)?;
                }
            }
        }
        writer.write_all(&output)
    }
}

pub(crate) fn cleanup(writer: &mut impl Write) {
    if let Some(painter) = PAINTER.get() {
        let _ = painter.lock().unwrap_or_else(|e| e.into_inner()).kitty.cleanup(writer);
    }
}
