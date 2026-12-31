//! Client-side image storage. Only placement commands cross SSH on warm frames.
use super::{Media, Placement, PlacementKind, Source, pixel_span};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use itertools::Itertools;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};

const QUERY_ID: u32 = 0xCD180001;
const BUDGET: usize = 64 * 1024 * 1024;
// A tmux server may survive its SSH client for days. Do not carry a
// terminal's graphics capability or uploaded image IDs into another client.
static PROBED_CLIENT: AtomicU64 = AtomicU64::new(0);
static RECHECK: AtomicBool = AtomicBool::new(false);
static CONFIRMED_CLIENT: AtomicU64 = AtomicU64::new(0);
static SHOWING: AtomicBool = AtomicBool::new(false);
static REFRESH: AtomicBool = AtomicBool::new(false);
static FOCUSED: AtomicBool = AtomicBool::new(true);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Context {
    pub client: u64,
    clients: usize,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
}

impl Context {
    // tmux broadcasts passthrough packets. Every viewer must see the whole
    // window at the same origin, even when the outer terminals differ in size.
    pub(super) fn parse<'a>(
        fields: &[&str],
        clients: impl Iterator<Item = &'a str>,
    ) -> Option<(Self, bool, [u16; 2])> {
        let ([attached, linked, active, in_mode], fields) = fields.split_first_chunk()?;
        let ([left, top, pw, ph], fields) = fields.split_first_chunk()?;
        let [ww, wh, status, status_position, pane_active, passthrough] = fields else {
            return None;
        };
        if *linked != "0" || !matches!(*passthrough, "on" | "all") {
            return None;
        }
        let number = |text: &str| text.parse::<u16>().ok();
        let (ww, wh) = (number(ww)?, number(wh)?);
        let status_rows = match *status {
            "off" | "0" => 0,
            "on" => 1,
            s => number(s)?,
        };
        let x = number(left)?;
        let top = number(top)?;
        let width = number(pw)?;
        let height = number(ph)?;
        if x.checked_add(width)? > ww || top.checked_add(height)? > wh {
            return None;
        }
        let y = top.checked_add(if *status_position == "top" { status_rows } else { 0 })?;
        let mut ids = Vec::new();
        let mut focused = false;
        let mut cell = [0, 0];
        for line in clients {
            let [term, cw, ch, tty, pid, flags, px, py] = line.split('|').collect_array()?;
            let size = [number(px)?, number(py)?];
            if (term != "WezTerm" && !term.starts_with("WezTerm "))
                || number(cw)? < ww
                || number(ch)? < wh.checked_add(status_rows)?
                || tty.is_empty()
                || pid.is_empty()
                || !crate::inline_raster::valid_cell(size)
                || flags.split(',').any(|f| matches!(f, "read-only" | "control"))
            {
                return None;
            }
            ids.push((tty, pid));
            focused |= flags.split(',').any(|flag| flag == "focused");
            // Use one stable raster size. Kitty scales it to the requested
            // cell rectangle on each viewer, independently of keyboard focus.
            cell = cell.max(size);
        }
        if ids.is_empty() || ids.len() != attached.parse::<usize>().ok()? {
            return None;
        }
        ids.sort_unstable();
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        ids.hash(&mut hash);
        let context = Self {
            client: hash.finish().max(1),
            clients: ids.len(),
            x,
            y,
            width,
            height,
            visible: *active == "1" && *in_mode == "0" && *pane_active == "1",
        };
        Some((context, focused, cell))
    }

    pub(super) fn confirmed(self) -> bool {
        CONFIRMED_CLIENT.load(Ordering::Relaxed) == self.client
    }
}

pub(super) fn probe_query(context: Option<Context>) -> Vec<u8> {
    let Some(context) = context.filter(|c| c.visible && focused()) else {
        return Vec::new();
    };
    if PROBED_CLIENT.swap(context.client, Ordering::Relaxed) == context.client {
        return Vec::new();
    }
    if std::env::var("CODEX_INLINE_MEDIA").ok().as_deref() != Some("1")
        || std::env::var("CODEX_INLINE_PROTOCOL").ok().as_deref() == Some("sixel")
    {
        return Vec::new();
    }
    // This ID is reserved solely for the query and never stores an image.
    format!("{TMUX}{ESC}_Ga=q,t=d,f=24,s=1,v=1,i={QUERY_ID};AAAA{ESC}\\{END}").into_bytes()
}

pub(super) fn observe_probe(buffer: &[u8], context: Option<Context>) -> bool {
    let Some(context) = context else { return false };
    // Wait for every attached terminal. Returning after the first reply
    // can leak a second APC into the composer and strand a SIXEL-only viewer.
    if probe_responses(buffer).filter(|&(_, _, success)| success).count() < context.clients {
        return false;
    }
    if PROBED_CLIENT.load(Ordering::Relaxed) != context.client {
        return false;
    }
    CONFIRMED_CLIENT.store(context.client, Ordering::Relaxed);
    REFRESH.store(true, Ordering::Relaxed);
    true
}

pub(crate) fn filter_probe(buffer: &[u8]) -> Vec<u8> {
    // Remove only our complete APC reply. Preserve keys, paste and incomplete
    // escape sequences for the existing startup input replay parser.
    let mut result = Vec::with_capacity(buffer.len());
    let mut previous = 0;
    for (start, end, _) in probe_responses(buffer) {
        result.extend_from_slice(&buffer[previous..start]);
        previous = end;
    }
    result.extend_from_slice(&buffer[previous..]);
    result
}

fn probe_responses(buffer: &[u8]) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
    static PREFIX: LazyLock<String> = LazyLock::new(|| format!("\x1b_Gi={QUERY_ID};"));
    let prefix = PREFIX.as_bytes();
    let mut paste = false;
    let mut i = 0;
    std::iter::from_fn(move || {
        loop {
            i += buffer[i..].iter().position(|&byte| byte == 0x1b)?;
            if buffer[i..].starts_with(b"\x1b[200~") {
                paste = true;
                i += 6;
            } else if buffer[i..].starts_with(b"\x1b[201~") {
                paste = false;
                i += 6;
            } else if !paste
                && buffer[i..].starts_with(prefix)
                && let Some(end) = buffer[i + prefix.len()..buffer.len().min(i + 256)]
                    .windows(2)
                    .position(|p| p == b"\x1b\\")
            {
                let end = i + prefix.len() + end + 2;
                let success = &buffer[i + prefix.len()..end] == b"OK\x1b\\";
                let start = i;
                i = end;
                return Some((start, end, success));
            } else {
                i += 1;
            }
        }
    })
}

pub(super) fn invalidate_changed_client(context: Option<Context>) {
    let client = context.map_or(0, |c| c.client);
    if PROBED_CLIENT.load(Ordering::Relaxed) != client {
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
        PROBED_CLIENT.store(0, Ordering::Relaxed);
    }
}

pub(super) fn schedule_recheck(context: Option<Context>) {
    if focused()
        && context.is_some_and(|c| c.visible && c.client != PROBED_CLIENT.load(Ordering::Relaxed))
    {
        RECHECK.store(true, Ordering::Release);
    }
}

pub(crate) fn take_recheck() -> bool {
    RECHECK.swap(false, Ordering::Acquire)
}

pub(crate) fn set_wake(callback: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(callback));
}
pub(crate) fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
}
fn focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}
pub(super) fn tick(changed: bool, focus_event: bool, foreground: bool) {
    // A deferred frame still needs a wake on blur. Only replay unchanged
    // placements for the foreground pane, including on focus return.
    let refresh = foreground && SHOWING.load(Ordering::Relaxed);
    if (changed || focus_event || refresh || RECHECK.load(Ordering::Acquire))
        && let Some(wake) = WAKE.get()
    {
        if refresh {
            REFRESH.store(true, Ordering::Relaxed);
        }
        wake();
    }
}

// All parameters inside the tmux wrapper are numbers. Escape the control
// characters once at their source instead of scanning the formatted command.
const TMUX: &str = "\x1bPtmux;";
const ESC: &str = "\x1b\x1b";
const END: &str = "\x1b\\";

pub(super) fn sync(writer: &mut impl Write, begin: bool) -> std::io::Result<()> {
    let mode = if begin { 'h' } else { 'l' };
    write!(writer, "{TMUX}{ESC}[?2026{mode}{END}")
}

// A full Kitty packet carries 4096 base64 characters. One tmux DCS keeps
// other panes from interleaving chunks. Only the APC delimiters contain ESC.
fn transmit(output: &mut Vec<u8>, id: u32, image: &[u8]) {
    const CHUNK: usize = 3072;
    let mut encoded = [0; 4096];
    output.reserve(image.len().div_ceil(3) * 4 + image.len().div_ceil(CHUNK) * 16 + 64);
    output.extend_from_slice(b"\x1bPtmux;");
    write!(output, "\x1b\x1b_Ga=t,t=d,f=100,i={id},").expect("write to Vec");
    let mut chunks = image.chunks(CHUNK);
    while let Some(chunk) = chunks.next() {
        let len = BASE64_STANDARD.encode_slice(chunk, &mut encoded).expect("bounded chunk");
        let more = chunks.len() != 0;
        output.extend_from_slice(if more { b"q=2,m=1;" } else { b"q=2,m=0;" });
        output.extend_from_slice(&encoded[..len]);
        output.extend_from_slice(b"\x1b\x1b\\");
        if more {
            output.extend_from_slice(b"\x1b\x1b_G");
        }
    }
    output.extend_from_slice(b"\x1b\\");
}

fn delete(output: &mut Vec<u8>, id: u32, placement: Option<u32>, data: bool) {
    let mode = if data { 'I' } else { 'i' };
    write!(output, "{TMUX}{ESC}_Ga=d,d={mode},i={id}").expect("write to Vec");
    if let Some(slot) = placement {
        write!(output, ",p={slot}").expect("write to Vec");
    }
    write!(output, ",q=2{ESC}\\{END}").expect("write to Vec");
}

struct Asset {
    id: u32,
    meta: Option<Media>,
    bytes: usize,
    age: u64,
    size: [u32; 2],
    direct: bool,
    // Kitty numbers placements per image. Map each slot to its frame index
    // so scrolling another column cannot renumber it.
    slots: Vec<usize>,
}
impl Asset {
    fn crop(&self, placement: &Placement) -> Option<[u32; 4]> {
        let cols = placement.area.width;
        let rows = placement.area.height;
        let [width, height] = self.size;
        match placement.source {
            Source::Pixels([x, y, w, h]) => {
                (x.checked_add(w)? <= width && y.checked_add(h)? <= height).then_some([x, y, w, h])
            }
            Source::Cells { left, top } => {
                let meta = self.meta.as_ref()?;
                if left + cols > meta.cols || top + rows > meta.rows {
                    return None;
                }
                if self.direct {
                    let (x, w) = pixel_span(width, left, cols, meta.cols);
                    let (y, h) = pixel_span(height, top, rows, meta.rows);
                    Some([x, y, w, h])
                } else {
                    let [cw, ch] = meta.cell.map(u32::from);
                    Some([
                        u32::from(left) * cw,
                        u32::from(top) * ch,
                        u32::from(cols) * cw,
                        u32::from(rows) * ch,
                    ])
                }
            }
        }
    }
}

struct Placed {
    id: u32,
    slot: u32,
    image: Placement,
    // The Kitty command after the cursor position in Cache::display.
    command: Range<usize>,
}

fn position(output: &mut Vec<u8>, context: Context, p: &Placement) {
    let row = context.y + p.area.y + 1;
    let col = context.x + p.area.x + 1;
    write!(output, "{TMUX}{ESC}7{ESC}[{row};{col}H").expect("write to Vec");
}

#[derive(Default)]
pub(super) struct Cache {
    client: u64,
    assets: HashMap<String, Asset>,
    placements: Vec<Placed>,
    // Placement commands only. Replaying an idle frame must never re-upload
    // pixels or repeat a deletion from a previous frame.
    display: Vec<u8>,
    next_id: u32,
    age: u64,
    bytes: usize,
    context: Option<Context>,
}

impl Cache {
    // Reserve a block of 4096 Kitty IDs for this process, distinct from Codex pets.
    fn allocate_id(&mut self) -> u32 {
        let base = 0xD0000000 | ((std::process::id() & 0xffff) << 12);
        loop {
            let id = base | self.next_id;
            self.next_id = (self.next_id + 1) & 0xfff;
            if !self.assets.values().any(|asset| asset.id == id) {
                return id;
            }
        }
    }

    // Replay placements on the observer's recovery tick, not every spinner frame.
    pub(super) fn needs_refresh(&self, context: Context) -> bool {
        REFRESH.swap(false, Ordering::Relaxed) || self.context != Some(context)
    }

    fn upload(&mut self, directory: &Path, p: &Placement, output: &mut Vec<u8>) -> Option<()> {
        let key = p.key.as_str();
        let data;
        let (meta, direct, (width, height), image) = if let PlacementKind::Draft(png) = &p.kind {
            let Source::Pixels([_, _, w, h]) = p.source else {
                return None;
            };
            (None, false, (w, h), png.as_ref())
        } else {
            let meta = Media::read(directory, key)?;
            let (path, direct) = meta.image_path(directory);
            if path.metadata().ok()?.len() > 32_000_000 {
                return None;
            }
            let size = image::image_dimensions(&path).ok()?;
            data = std::fs::read(path).ok()?;
            (Some(meta), direct, size, data.as_slice())
        };
        let bytes = width as usize * height as usize * 4;
        if bytes > BUDGET {
            return None;
        }
        while self.bytes + bytes > BUDGET || self.assets.len() >= 64 {
            let oldest = self
                .assets
                .iter()
                .filter(|(_, a)| a.age != self.age)
                .min_by_key(|(_, a)| a.age)
                .map(|(k, _)| k.clone())?;
            let asset = self.assets.remove(&oldest)?;
            self.bytes -= asset.bytes;
            delete(output, asset.id, None, true);
        }
        let id = self.allocate_id();
        transmit(output, id, image);
        self.bytes += bytes;
        self.assets.insert(
            key.into(),
            Asset {
                id,
                meta,
                bytes,
                age: self.age,
                size: [width, height],
                direct,
                slots: Vec::new(),
            },
        );
        Some(())
    }

    fn place(
        &mut self,
        directory: &Path,
        p: &Placement,
        context: Context,
        index: usize,
        output: &mut Vec<u8>,
    ) -> Option<Placed> {
        let area = p.area;
        if area.right() > context.width || area.bottom() > context.height {
            return None;
        }
        let asset = match self.assets.get_mut(&p.key) {
            Some(asset) => asset,
            None => {
                self.upload(directory, p, output)?;
                self.assets.get_mut(&p.key)?
            }
        };
        let [x, y, w, h] = asset.crop(p)?;
        if asset.age != self.age {
            asset.age = self.age;
            asset.slots.clear();
        }
        asset.slots.push(index);
        let slot = asset.slots.len() as u32;
        let id = asset.id;
        // The cursor and graphics command must share client coordinates.
        position(&mut self.display, context, p);
        let start = self.display.len();
        write!(self.display,
            "{ESC}_Ga=p,i={id},p={slot},q=2,x={x},y={y},w={w},h={h},c={},r={},C=1{ESC}\\{ESC}8{END}",
            area.width, area.height,
        ).expect("write to Vec");
        Some(Placed { id, slot, image: p.clone(), command: start..self.display.len() })
    }

    // Scrolling often changes only the cursor coordinates. Reuse the crop,
    // IDs and formatted graphics commands, including any stationary column.
    fn scroll(&mut self, context: Context, media: &[Placement]) -> Option<Vec<u8>> {
        if self.placements.len() != media.len() {
            return None;
        }
        let mut moved = false;
        for (placed, p) in self.placements.iter().zip(media) {
            let old = &placed.image;
            if old == p {
                continue;
            }
            if p.kind != PlacementKind::Transcript
                || old.kind != p.kind
                || old.key != p.key
                || old.source != p.source
                || old.area.as_size() != p.area.as_size()
                || p.area.right() > context.width
                || p.area.bottom() > context.height
            {
                return None;
            }
            moved = true;
        }
        if !moved {
            return Some(self.display.clone());
        }
        let mut output = Vec::with_capacity(self.display.len() + 4 * media.len());
        for (placed, p) in self.placements.iter_mut().zip(media) {
            position(&mut output, context, p);
            let start = output.len();
            output.extend_from_slice(&self.display[placed.command.clone()]);
            placed.command = start..output.len();
            placed.image.area = p.area;
        }
        self.display.clone_from(&output);
        Some(output)
    }

    // Keep removals before text scrolling separate from replacements that
    // must wait until the incoming image has been displayed.
    pub(super) fn frame(
        &mut self,
        directory: &Path,
        media: &mut Vec<Placement>,
        context: Context,
    ) -> (Vec<u8>, Vec<u8>) {
        // A client can remain attached across a membership change. Retire
        // its old image IDs after the replacement is available.
        let mut stale = Vec::new();
        if self.client != context.client {
            self.discard(&mut stale);
            self.client = context.client;
        }
        SHOWING.store(!media.is_empty(), Ordering::Relaxed);
        let same_context = self.context == Some(context);
        if context.visible
            && same_context
            && let Some(packet) = self.scroll(context, media)
        {
            return (Vec::new(), packet);
        }
        self.context = Some(context);
        self.display.clear();
        let mut output = Vec::new();
        let mut next = Vec::new();
        if context.visible {
            self.age += 1;
            next.reserve(media.len());
            self.display.reserve(media.len() * 96);
            media.retain(|p| {
                let Some(placed) = self.place(directory, p, context, next.len(), &mut output)
                else {
                    return false;
                };
                next.push(placed);
                true
            });
            output.extend_from_slice(&self.display);
        }
        let mut retired = Vec::new();
        let mut replacements = None;
        for Placed { id, slot, image: old, .. } in &self.placements {
            // Eviction already sent a delete for the entire asset.
            let Some(asset) = self.assets.get(&old.key).filter(|asset| asset.id == *id) else {
                continue;
            };
            if context.visible
                && asset.age == self.age
                && let Some(&index) = asset.slots.get(*slot as usize - 1)
            {
                if !same_context || !old.can_replace(&media[index]) {
                    delete(&mut retired, *id, Some(*slot), false);
                }
                continue;
            }
            // Build the area index only when a slot disappears. A selection
            // or PDF page change can replace the image at the same position.
            let replaced = same_context
                && context.visible
                && replacements
                    .get_or_insert_with(|| {
                        media.iter().map(|p| (p.area, p)).collect::<HashMap<_, _>>()
                    })
                    .get(&old.area)
                    .is_some_and(|new| old.can_replace(new));
            let target = if replaced || !context.visible { &mut output } else { &mut retired };
            delete(target, *id, Some(*slot), false);
        }
        output.extend_from_slice(&stale);
        self.placements = next;
        (retired, output)
    }

    pub(super) fn discard(&mut self, output: &mut Vec<u8>) {
        SHOWING.store(false, Ordering::Relaxed);
        for asset in self.assets.values() {
            delete(output, asset.id, None, true);
        }
        self.assets.clear();
        self.placements.clear();
        self.display.clear();
        self.context = None;
        self.bytes = 0;
        self.client = 0;
    }

    pub(super) fn cleanup(&mut self, writer: &mut impl Write) -> std::io::Result<()> {
        SHOWING.store(false, Ordering::Relaxed);
        let mut output = Vec::new();
        if self.client != 0 {
            self.discard(&mut output);
            sync(&mut output, false)?;
        }
        writer.write_all(&output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn shared_window_requires_matching_origins_and_stable_client_identity() {
        let pane =
            ["2", "0", "1", "0", "0", "1", "172", "37", "172", "38", "on", "bottom", "1", "all"];
        let a = "WezTerm 2024|172|39|/dev/pts/1|12|attached,focused|22|48";
        let b = "WezTerm 2026|190|45|/dev/pts/2|13|attached|20|44";
        let parse = |clients: [&str; 2]| Context::parse(&pane, clients.into_iter());
        let (ctx, focused, cell) = parse([a, b]).unwrap();
        assert!(ctx.visible && focused);
        assert_eq!((ctx.y, ctx.clients, cell), (1, 2, [22, 48]));
        assert_eq!(parse([b, &a.replace(",focused", "")]), Some((ctx, false, cell)));
        assert_ne!(parse([a, &b.replace("|13|", "|14|")]).unwrap().0.client, ctx.client);
        assert!(Context::parse(&pane, [a].into_iter()).is_none());
        assert!(parse([a, &b.replace("190", "171")]).is_none());
        assert!(parse([a, &b.replace("WezTerm", "Other")]).is_none());
    }

    #[test]
    fn scroll_reuses_commands_across_digit_boundaries_and_preserves_duplicate_slots() {
        let context = Context {
            client: 1,
            clients: 2,
            x: 0,
            y: 1,
            width: 172,
            height: 37,
            visible: true,
        };
        let mut cache = Cache::default();
        let tile = |key: &str, x, y| Placement {
            key: key.into(),
            area: Rect::new(x, y, 4, 1),
            source: Source::Pixels([0, 0, 88, 48]),
            kind: PlacementKind::Draft(key.as_bytes().into()),
        };
        let mut media = vec![tile("a", 2, 7), tile("b", 110, 8), tile("a", 2, 16)];
        let dir = Path::new(".");
        // Seed the in-memory assets without a filesystem or terminal.
        cache.frame(dir, &mut media, context);
        for p in &mut media {
            p.kind = PlacementKind::Transcript;
        }
        let (_, original) = cache.frame(dir, &mut media, context);
        media[0].area.y = 9;
        let moved = cache.scroll(context, &media).unwrap();
        assert_eq!(
            String::from_utf8(moved).unwrap(),
            String::from_utf8(original.clone()).unwrap().replacen("[9;3H", "[11;3H", 1)
        );
        media[0].area.y = 7;
        assert_eq!(cache.scroll(context, &media), Some(original));
        media.swap(0, 1);
        let (retired, packet) = cache.frame(dir, &mut media, context);
        assert!(retired.is_empty());
        assert_eq!(String::from_utf8(packet).unwrap().matches("_Ga=p,").count(), 3);
        media.pop();
        let (retired, packet) = cache.frame(dir, &mut media, context);
        assert!(String::from_utf8(retired).unwrap().contains(",p=2,"));
        assert!(!String::from_utf8(packet).unwrap().contains("_Ga=d,"));
        media[0].source = Source::Pixels([1, 0, 87, 48]);
        assert!(cache.scroll(context, &media).is_none());
    }
}
