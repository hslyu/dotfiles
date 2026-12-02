//! Client-side image storage. Only placement commands cross SSH on warm frames.
use super::{Media, Placement, Source, pixel_span};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const QUERY_ID: u32 = 0xCD180001;
const BUDGET: usize = 64 * 1024 * 1024;
static CONFIRMED_CLIENT: AtomicU64 = AtomicU64::new(0);
static SHOWING: AtomicBool = AtomicBool::new(false);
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

#[cfg(test)]
mod viewport_tests {
    use super::*;
    use crate::inline_media::{PlacementKind, clip_viewports, viewport};
    use ratatui::layout::Rect;

    fn context() -> Context {
        Context {
            client: 42,
            x: 0,
            y: 0,
            width: 100,
            height: 40,
            visible: true,
        }
    }

    fn asset(directory: &Path, key: &str, color: [u8; 3]) {
        let folder = directory.join(key);
        std::fs::create_dir_all(&folder).unwrap();
        image::RgbImage::from_pixel(16, 16, image::Rgb(color))
            .save(folder.join("image.jpg"))
            .unwrap();
        let meta = Media {
            key: key.into(),
            cols: 2,
            rows: 1,
            cell: [8, 16],
        };
        std::fs::write(
            folder.join("media.json"),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn viewport_replacement_uploads_and_places_before_deleting_old_image() {
        let dir = tempfile::tempdir().unwrap();
        asset(dir.path(), "1111111111111111", [255, 0, 0]);
        asset(dir.path(), "2222222222222222", [0, 0, 255]);
        let first = viewport(Rect::new(0, 1, 2, 1), "1111111111111111", None);
        let next = Placement {
            key: "2222222222222222".into(),
            ..first.clone()
        };
        let mut cache = Cache::default();
        assert_eq!(cache.frame(dir.path(), &[first], context()).0.len(), 1);
        assert!(
            cache.retire(context(), &[next.clone()]).is_empty(),
            "keep a fixed viewport visible during upload"
        );
        let (_, bytes) = cache.frame(dir.path(), &[next.clone()], context());
        let wire = String::from_utf8(bytes).unwrap();
        let upload = wire.find("a=t,").unwrap();
        let place = wire.find("a=p,").unwrap();
        let delete = wire.find("a=d,").unwrap();
        assert!(upload < place && place < delete, "{wire}");
        let moved = Placement {
            area: Rect::new(1, 1, 2, 1),
            ..next.clone()
        };
        assert!(
            !cache.retire(context(), &[moved]).is_empty(),
            "moving layouts still retire before text moves"
        );
        let normal = Placement {
            kind: PlacementKind::Transcript,
            ..next
        };
        assert!(!cache.retire(context(), &[normal]).is_empty());
    }

    #[test]
    fn zoom_updates_the_cached_source_crop_without_an_upload() {
        let dir = tempfile::tempdir().unwrap();
        asset(dir.path(), "1111111111111111", [255, 0, 0]);
        let first = viewport(Rect::new(0, 1, 2, 1), "1111111111111111", Some([0, 0, 16, 16]));
        let next = viewport(Rect::new(0, 1, 4, 1), &first.key, Some([4, 2, 8, 12]));
        let mut cache = Cache::default();
        let (_, initial) = cache.frame(dir.path(), &[first], context());
        assert!(String::from_utf8_lossy(&initial).contains("a=t,"));
        assert!(
            cache
                .retire(context(), std::slice::from_ref(&next))
                .is_empty()
        );
        let (painted, bytes) = cache.frame(dir.path(), &[next], context());
        let wire = String::from_utf8(bytes).unwrap();
        assert_eq!(painted.len(), 1);
        assert!(wire.contains("x=4,y=2,w=8,h=12,c=4,r=1"));
        assert!(!wire.contains("a=t,") && !wire.contains("a=d,"));
    }

    #[test]
    fn popup_retires_the_original_placement_and_reuses_the_cached_image() {
        let dir = tempfile::tempdir().unwrap();
        let key = "1111111111111111";
        asset(dir.path(), key, [255, 0, 0]);
        let original = viewport(Rect::new(0, 1, 4, 2), key, Some([0, 0, 16, 16]));
        let mut cache = Cache::default();
        cache.frame(dir.path(), std::slice::from_ref(&original), context());

        let mut clipped = vec![original.clone()];
        clip_viewports(&mut clipped, Rect::new(1, 0, 2, 4));
        assert!(!cache.retire(context(), &clipped).is_empty());
        let (painted, wire) = cache.frame(dir.path(), &clipped, context());
        let wire = String::from_utf8(wire).unwrap();
        assert_eq!(painted, clipped);
        assert!(wire.contains("x=0,y=0,w=4,h=16,c=1,r=2"));
        assert!(wire.contains("x=12,y=0,w=4,h=16,c=1,r=2"));
        assert!(!wire.contains("a=t,"));
        assert!(!cache.retire(context(), &[original]).is_empty());
    }

    #[test]
    fn cached_graphics_requires_tmux_wezterm_identity_and_graphics_reply() {
        let mut fields = [
            "xterm(390)",
            "1",
            "0",
            "1",
            "0",
            "0",
            "0",
            "100",
            "40",
            "100",
            "40",
            "100",
            "41",
            "on",
            "bottom",
            "/dev/pts/42",
            "42",
            "1",
            "focused",
            "on",
        ];
        assert!(Context::parse(&fields).is_none());
        fields[0] = "";
        assert!(Context::parse(&fields).is_none());
        fields[0] = "WezTerm 20240203-110809-5046fc22";
        let context = Context::parse(&fields).unwrap();
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
        assert!(!observe_probe(&response(), None));
        assert!(!observe_probe(b"", Some(context)));
        assert!(!context.confirmed());
        assert!(observe_probe(&response(), Some(context)));
        assert!(context.confirmed());
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
    }
}

impl Context {
    // Fail closed for ambiguous client coordinates (multiple clients, zoomed
    // viewports, linked windows, or disabled passthrough). Native SIXEL remains
    // available in those cases. pane_top already includes a top pane border.
    pub(super) fn parse(fields: &[&str]) -> Option<Self> {
        let [
            term_type,
            attached,
            linked,
            active,
            in_mode,
            left,
            top,
            pw,
            ph,
            ww,
            wh,
            cw,
            ch,
            status,
            status_position,
            tty,
            pid,
            pane_active,
            client_flags,
            passthrough,
        ] = fields
        else {
            return None;
        };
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
        let y = number(top)?.checked_add(if *status_position == "top" {
            status_rows
        } else {
            0
        })?;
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
        Some(Self {
            client: hash.finish().max(1),
            x,
            y,
            width,
            height,
            visible: *active == "1"
                && *in_mode == "0"
                && *pane_active == "1"
                && client_flags.split(',').any(|flag| flag == "focused"),
        })
    }

    pub(super) fn confirmed(self) -> bool {
        CONFIRMED_CLIENT.load(Ordering::Relaxed) == self.client
    }
}

pub(super) fn probe_query(context: Option<Context>) -> Vec<u8> {
    let Some(_) = context else { return Vec::new() };
    if std::env::var("CODEX_INLINE_MEDIA").ok().as_deref() != Some("1")
        || std::env::var("CODEX_INLINE_PROTOCOL").ok().as_deref() == Some("sixel")
    {
        return Vec::new();
    }
    let mut query = Vec::new();
    passthrough(
        &mut query,
        format!("\x1b_Ga=q,t=d,f=24,s=1,v=1,i={QUERY_ID};AAAA\x1b\\").as_bytes(),
    );
    // This ID is reserved solely for the query and never stores an image.
    query
}

fn response() -> Vec<u8> {
    format!("\x1b_Gi={QUERY_ID};OK\x1b\\").into_bytes()
}

pub(super) fn observe_probe(buffer: &[u8], context: Option<Context>) -> bool {
    let Some(context) = context else { return false };
    if !probe_responses(buffer)
        .iter()
        .any(|(_, _, success)| *success)
    {
        return false;
    }
    CONFIRMED_CLIENT.store(context.client, Ordering::Relaxed);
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

fn probe_responses(buffer: &[u8]) -> Vec<(usize, usize, bool)> {
    let prefix = format!("\x1b_Gi={QUERY_ID};").into_bytes();
    let mut result = Vec::new();
    let mut paste = false;
    let mut i = 0;
    while i < buffer.len() {
        if buffer[i..].starts_with(b"\x1b[200~") {
            paste = true;
            i += 6;
        } else if buffer[i..].starts_with(b"\x1b[201~") {
            paste = false;
            i += 6;
        } else if !paste
            && buffer[i..].starts_with(&prefix)
            && let Some(end) = buffer[i + prefix.len()..buffer.len().min(i + 256)]
                .windows(2)
                .position(|p| p == b"\x1b\\")
        {
            let end = i + prefix.len() + end + 2;
            result.push((i, end, buffer[i..end] == response()));
            i = end;
        } else {
            i += 1;
        }
    }
    result
}

pub(super) fn invalidate_changed_client(context: Option<Context>) {
    let confirmed = CONFIRMED_CLIENT.load(Ordering::Relaxed);
    if confirmed != 0 && context.is_none_or(|c| c.client != confirmed) {
        // A reply from the previous physical terminal cannot establish the
        // capability or cache contents of a newly attached client.
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
    }
}

pub(crate) fn set_wake(callback: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(callback));
}
pub(crate) fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
    // Returning focus is drawn once the observer has fresh pane coordinates.
    // An immediate wake would commit a blank image frame from stale visibility.
    if !focused && let Some(wake) = WAKE.get() {
        wake();
    }
}
pub(super) fn focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}
pub(super) fn tick() {
    if SHOWING.load(Ordering::Relaxed)
        && let Some(wake) = WAKE.get()
    {
        wake();
    }
}

fn passthrough(output: &mut Vec<u8>, command: &[u8]) {
    output.extend_from_slice(b"\x1bPtmux;");
    for &byte in command {
        output.push(byte);
        if byte == 0x1b {
            output.push(byte);
        }
    }
    output.extend_from_slice(b"\x1b\\");
}

pub(super) fn sync(writer: &mut impl Write, begin: bool) -> std::io::Result<()> {
    let mut output = Vec::new();
    passthrough(
        &mut output,
        if begin {
            b"\x1b[?2026h"
        } else {
            b"\x1b[?2026l"
        },
    );
    writer.write_all(&output)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for b in bytes.chunks(3) {
        let n = (u32::from(b[0]) << 16)
            | (u32::from(*b.get(1).unwrap_or(&0)) << 8)
            | u32::from(*b.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            result.push(if i > b.len() {
                '='
            } else {
                TABLE[((n >> shift) & 63) as usize] as char
            });
        }
    }
    result
}

fn delete(output: &mut Vec<u8>, id: u32, placement: Option<u32>, data: bool) {
    let placement = placement.map(|p| format!(",p={p}")).unwrap_or_default();
    passthrough(
        output,
        format!(
            "\x1b_Ga=d,d={},i={id}{placement},q=2\x1b\\",
            if data { 'I' } else { 'i' }
        )
        .as_bytes(),
    );
}

struct Asset {
    id: u32,
    meta: Media,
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
        let meta = &self.meta;
        match placement.source {
            Source::Pixels([x, y, w, h]) => {
                (x.checked_add(w)? <= width && y.checked_add(h)? <= height).then_some([x, y, w, h])
            }
            Source::Cells { left, top } => {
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

pub(super) struct Cache {
    client: u64,
    assets: HashMap<String, Asset>,
    placements: HashMap<(u32, u32), Placement>,
    next_id: u32,
    age: u64,
    bytes: usize,
    context: Option<Context>,
}
impl Default for Cache {
    fn default() -> Self {
        // Distinct from Codex's transcript/pet IDs and from other live Codex
        // processes sharing the same physical terminal.
        Self {
            client: 0,
            assets: HashMap::new(),
            placements: HashMap::new(),
            next_id: 0xD0000000 | ((std::process::id() & 0xffff) << 12),
            age: 0,
            bytes: 0,
            context: None,
        }
    }
}
impl Cache {
    pub(super) fn retire(&self, context: Context, next: &[Placement]) -> Vec<u8> {
        let mut output = Vec::new();
        if context.client == self.client {
            // Remove images before tmux applies text insert/delete/scroll
            // operations. WezTerm's recorded placement rows do not follow all
            // of those cell moves, leaving orphaned image strips otherwise.
            let ids: HashSet<_> = self
                .placements
                .iter()
                .filter_map(|(&(id, slot), old)| {
                    let fixed = self.context == Some(context)
                        && next.get((slot - 1) as usize).is_some_and(|new| old.can_replace(new));
                    (!fixed).then_some(id)
                })
                .collect();
            for id in ids {
                delete(&mut output, id, None, false);
            }
        }
        output
    }
    fn upload(&mut self, directory: &Path, key: &str, output: &mut Vec<u8>) -> Option<()> {
        if self.assets.contains_key(key) {
            return Some(());
        }
        let meta = Media::read(directory, key)?;
        let jpeg = directory.join(key).join("image.jpg");
        let direct = jpeg.is_file();
        let path = if direct {
            jpeg
        } else {
            directory.join(key).join("image.png")
        };
        if path.metadata().ok()?.len() > 32_000_000 {
            return None;
        }
        let (width, height) = image::image_dimensions(&path).ok()?;
        let png = std::fs::read(path).ok()?;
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
        while self.assets.values().any(|asset| asset.id == self.next_id) {
            self.next_id = (self.next_id & 0xfffff000) | ((self.next_id + 1) & 0xfff);
        }
        let id = self.next_id;
        self.next_id = (self.next_id & 0xfffff000) | ((self.next_id + 1) & 0xfff);
        let encoded = base64(&png);
        let chunks = encoded.as_bytes().chunks(4096);
        let count = chunks.len();
        let mut transaction = Vec::new();
        for (index, chunk) in chunks.enumerate() {
            let mut command = if index == 0 {
                format!(
                    "\x1b_Ga=t,t=d,f=100,i={id},q=2,m={};",
                    u8::from(index + 1 < count)
                )
                .into_bytes()
            } else {
                format!("\x1b_Gq=2,m={};", u8::from(index + 1 < count)).into_bytes()
            };
            command.extend_from_slice(chunk);
            command.extend_from_slice(b"\x1b\\");
            transaction.extend_from_slice(&command);
        }
        // One tmux DCS keeps uploads from different panes from interleaving
        // their Kitty continuation chunks on the same physical terminal.
        passthrough(output, &transaction);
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
            },
        );
        Some(())
    }

    pub(super) fn frame(
        &mut self,
        directory: &Path,
        media: &[Placement],
        context: Context,
    ) -> (Vec<Placement>, Vec<u8>) {
        if self.client != context.client {
            self.assets.clear();
            self.placements.clear();
            self.bytes = 0;
            self.client = context.client;
        }
        SHOWING.store(!media.is_empty(), Ordering::Relaxed);
        let mut output = Vec::new();
        if !context.visible {
            for &(id, p) in self.placements.keys() {
                delete(&mut output, id, Some(p), false);
            }
            self.placements.clear();
            self.context = Some(context);
            return (media.to_vec(), output);
        }
        self.age += 1;
        let mut painted = Vec::new();
        let mut next = HashMap::new();
        let mut display = Vec::new();
        for (index, p) in media.iter().enumerate() {
            let area = p.area;
            if area.right() > context.width || area.bottom() > context.height {
                continue;
            }
            if self.upload(directory, &p.key, &mut output).is_none() {
                continue;
            }
            let asset = self.assets.get_mut(&p.key).unwrap();
            let Some([x, y, w, h]) = asset.crop(p) else {
                continue;
            };
            asset.age = self.age;
            let id = asset.id;
            let slot = index as u32 + 1;
            next.insert((id, slot), p.clone());
            // Cursor positioning and graphics must be inside the SAME tmux
            // wrapper. A pane-local CUP outside it is not a client coordinate.
            passthrough(&mut display, format!(
                "\x1b7\x1b[{};{}H\x1b_Ga=p,i={id},p={slot},q=2,x={x},y={y},w={w},h={h},c={},r={},C=1\x1b\\\x1b8",
                context.y + area.y + 1,
                context.x + area.x + 1,
                area.width,
                area.height,
            ).as_bytes());
            painted.push(p.clone());
        }
        // Install the replacement before removing the previous placement.
        // In particular, a slow upload must leave the old viewport visible.
        output.extend_from_slice(&display);
        for &(id, p) in self.placements.keys().filter(|key| !next.contains_key(key)) {
            delete(&mut output, id, Some(p), false);
        }
        self.placements = next;
        self.context = Some(context);
        (painted, output)
    }

    pub(super) fn cleanup(&mut self, writer: &mut impl Write) -> std::io::Result<()> {
        SHOWING.store(false, Ordering::Relaxed);
        let mut output = Vec::new();
        for asset in self.assets.values() {
            delete(&mut output, asset.id, None, true);
        }
        if self.client != 0 {
            passthrough(&mut output, b"\x1b[?2026l");
        }
        self.assets.clear();
        self.placements.clear();
        self.bytes = 0;
        writer.write_all(&output)
    }
}
