//! Client-side image storage. Only placement commands cross SSH on warm frames.
use super::{Media, Placement, Source, pixel_span};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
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
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
}

impl Context {
    // Fail closed for ambiguous client coordinates (multiple clients, zoomed
    // viewports, linked windows, or disabled passthrough). Native SIXEL remains
    // available in those cases. pane_top already includes a top pane border.
    pub(super) fn parse(fields: &[&str]) -> Option<(Self, bool)> {
        let ([term_type, attached, linked, active, in_mode], fields) =
            fields.split_first_chunk()?;
        let ([left, top, pw, ph], fields) = fields.split_first_chunk()?;
        let ([ww, wh, cw, ch], fields) = fields.split_first_chunk()?;
        let ([status, status_position, tty, pid], fields) = fields.split_first_chunk()?;
        let [pane_active, client_flags, passthrough] = fields else { return None };
        // tmux already queried the attached terminal's identity, even when
        // SSH advertises TERM=xterm-256color. A second XTVERSION reply can reach
        // the pane as keyboard input.
        if (*term_type != "WezTerm" && !term_type.starts_with("WezTerm "))
            || *attached != "1"
            || *linked != "0"
            || !matches!(*passthrough, "on" | "all")
        {
            return None;
        }
        let number = |text: &str| text.parse::<u16>().ok();
        let (ww, wh, cw, ch) = (number(ww)?, number(wh)?, number(cw)?, number(ch)?);
        let status_rows = match *status {
            "off" | "0" => 0,
            "on" => 1,
            s => number(s)?,
        };
        if ww != cw || wh.checked_add(status_rows)? != ch {
            return None;
        }
        let x = number(left)?;
        let y =
            number(top)?.checked_add(if *status_position == "top" { status_rows } else { 0 })?;
        let width = number(pw)?;
        let height = number(ph)?;
        if x.checked_add(width)? > cw
            || y.checked_add(height)? > ch
            || tty.is_empty()
            || pid.is_empty()
        {
            return None;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (tty, pid).hash(&mut hash);
        // An obscuring macOS window changes keyboard focus, not the pane's
        // location or visibility. Keep focus out of the placement cache key.
        let focused = client_flags.split(',').any(|flag| flag == "focused");
        let context = Self {
            client: hash.finish().max(1),
            x,
            y,
            width,
            height,
            visible: *active == "1" && *in_mode == "0" && *pane_active == "1",
        };
        Some((context, focused))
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
    if !probe_responses(buffer).any(|(_, _, success)| success) {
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

#[derive(Default)]
pub(super) struct Cache {
    client: u64,
    assets: HashMap<String, Asset>,
    // The position in this vector is the Kitty slot minus one. Keep a hole
    // for a failed upload so later images retain their original slot IDs.
    placements: Vec<Option<(u32, Placement)>>,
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

    pub(super) fn retire(&self, context: Context, next: &[Placement]) -> Vec<u8> {
        let mut output = Vec::new();
        if context.client == self.client {
            // Remove images before tmux applies text insert/delete/scroll
            // operations. WezTerm's recorded placement rows do not follow all
            // of those cell moves, leaving orphaned image strips otherwise.
            let mut retired = HashSet::new();
            for (index, slot) in self.placements.iter().enumerate() {
                let Some((id, old)) = slot else { continue };
                let fixed = self.context == Some(context)
                    && next.get(index).is_some_and(|new| old.can_replace(new));
                if !fixed && retired.insert(*id) {
                    delete(&mut output, *id, None, false);
                }
            }
        }
        output
    }

    fn upload(&mut self, directory: &Path, p: &Placement, output: &mut Vec<u8>) -> Option<()> {
        let key = p.key.as_str();
        let data;
        let (meta, direct, (width, height), image) =
            if let super::PlacementKind::Draft(png) = &p.kind {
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
            Asset { id, meta, bytes, age: self.age, size: [width, height], direct },
        );
        Some(())
    }

    fn place(
        &mut self,
        directory: &Path,
        p: &Placement,
        context: Context,
        slot: u32,
        output: &mut Vec<u8>,
    ) -> Option<u32> {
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
        asset.age = self.age;
        let id = asset.id;
        // The cursor and graphics command must share client coordinates.
        write!(self.display,
            "{TMUX}{ESC}7{ESC}[{};{}H{ESC}_Ga=p,i={id},p={slot},q=2,x={x},y={y},w={w},h={h},c={},r={},C=1{ESC}\\{ESC}8{END}",
            context.y + area.y + 1, context.x + area.x + 1, area.width, area.height,
        ).expect("write to Vec");
        Some(id)
    }

    pub(super) fn frame(
        &mut self,
        directory: &Path,
        media: &mut Vec<Placement>,
        context: Context,
    ) -> Vec<u8> {
        if self.client != context.client {
            self.assets.clear();
            self.placements.clear();
            self.bytes = 0;
            self.client = context.client;
        }
        SHOWING.store(!media.is_empty(), Ordering::Relaxed);
        if context.visible
            && self.context == Some(context)
            && self.placements.len() == media.len()
            && self
                .placements
                .iter()
                .zip(media.iter())
                .all(|(old, p)| old.as_ref().is_some_and(|(_, prev)| prev == p))
        {
            return self.display.clone();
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
                let id = self.place(directory, p, context, next.len() as u32 + 1, &mut output);
                next.push(id.map(|id| (id, p.clone())));
                id.is_some()
            });
            output.extend_from_slice(&self.display);
        }
        // A slow upload must leave the old viewport visible until replacement.
        for (i, old) in self.placements.iter().enumerate() {
            if let Some((id, _)) = old
                && !matches!(next.get(i), Some(Some((new, _))) if new == id)
            {
                delete(&mut output, *id, Some(i as u32 + 1), false);
            }
        }
        self.placements = next;
        output
    }

    pub(super) fn cleanup(&mut self, writer: &mut impl Write) -> std::io::Result<()> {
        SHOWING.store(false, Ordering::Relaxed);
        let mut output = Vec::new();
        for asset in self.assets.values() {
            delete(&mut output, asset.id, None, true);
        }
        if self.client != 0 {
            sync(&mut output, false)?;
        }
        self.assets.clear();
        self.placements.clear();
        self.display.clear();
        self.context = None;
        self.bytes = 0;
        writer.write_all(&output)
    }
}
